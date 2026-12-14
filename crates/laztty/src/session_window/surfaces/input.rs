use super::{AttachedWindow, Id, PageAction, Surfaces, Target};
use crate::{
    host::webview::{
        input::{button_message, mouse_keys, wheel_deltas},
        placement::pointer_in_viewport,
    },
    session_wire::Command,
};
use anyhow::Result;
use laztty_core::MouseButton;
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Controls::WM_MOUSELEAVE,
        WindowsAndMessaging::{WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL},
    },
};
use winit::{
    event::{ElementState, MouseScrollDelta},
    window::CursorIcon,
};

#[cfg(test)]
mod tests;

impl Surfaces {
    fn pane_changed(&self, active_pane: Option<u64>) -> (bool, bool) {
        (
            self.focused.is_some_and(|id| Some(id.0) != active_pane),
            self.hover.is_some_and(|id| Some(id.0) != active_pane),
        )
    }

    fn hit(&self, point: POINT) -> Option<(Target, POINT)> {
        let captured = self.buttons != 0;
        self.targets
            .iter()
            .rev()
            .filter(|t| t.interactive && (!captured || Some(t.id) == self.focused))
            .find_map(|&target| {
                let (local, inside) = pointer_in_viewport(target.placement, point);
                (captured || inside).then_some((target, local))
            })
    }
}

impl AttachedWindow {
    pub(in crate::session_window) fn surface_target(
        &self,
        point: POINT,
    ) -> Option<(Target, POINT)> {
        if !self.show_surfaces()
            || (self.surfaces.buttons == 0
                && (self.chrome.covers(point) || self.configured_point(point).is_some()))
        {
            return None;
        }
        self.surfaces.hit(point)
    }

    pub(in crate::session_window) fn surface_pane_changed(&mut self) {
        let (blur, leave) = self.surfaces.pane_changed(self.active_terminal());
        if blur {
            self.blur_surface();
        }
        if leave {
            self.surface_leave();
        }
    }

    pub(in crate::session_window) fn surface_leave(&mut self) {
        if let Some(id) = self.surfaces.hover.take()
            && let Some(page) = self.surfaces.pages.get(&id)
            && let Err(error) = page.view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
        {
            tracing::warn!("leave Orzma WebView2: {error:#}");
        }
    }

    pub(in crate::session_window) fn surface_cancel_drag(&mut self) {
        let mut buttons = std::mem::take(&mut self.surfaces.buttons);
        if let Some(id) = self.surfaces.focused
            && let Some(page) = self.surfaces.pages.get(&id)
        {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                let (mask, _, kind) = button_message(button);
                if buttons & mask != 0 {
                    buttons &= !mask;
                    let _ = page.view.mouse(kind, buttons, 0, -1, -1);
                }
            }
        }
        self.surface_leave();
    }

    pub(in crate::session_window) fn blur_surface(&mut self) {
        if self.surfaces.focused.is_none() {
            return;
        }
        self.surface_cancel_drag();
        if let Some(id) = self.surfaces.focused.take()
            && let Some(page) = self.surfaces.pages.get(&id)
        {
            page.view.set_input_focus(false);
            let _ = page.send(&self.client, id, PageAction::Focus(false));
            self.shortcut.borrow_mut().leader_deadline = None;
            if page.view.has_native_focus() {
                self.focus_terminal_hwnd();
            }
        }
    }

    pub(super) fn focus_surface(&mut self, id: Id) -> Result<()> {
        if self.surfaces.focused == Some(id)
            && (self.surfaces.focused() || self.surfaces.captured())
        {
            return Ok(());
        }
        if !self.show_surfaces() || !self.surfaces.accepts(id) {
            return Ok(());
        }
        self.release_keys();
        self.restore_terminal_focus();
        if self.active_pane() != Some(id.0) {
            self.send(Command::FocusPane(id.0));
        }
        let page = &self.surfaces.pages[&id];
        page.view
            .set_modal_shortcuts(&self.shortcut.borrow().printable_shortcuts());
        page.view.focus()?;
        page.view.set_input_focus(true);
        self.surfaces.focused = Some(id);
        if let Err(error) = page.send(&self.client, id, PageAction::Focus(true)) {
            tracing::warn!("notify Orzma focus: {error:#}");
        }
        Ok(())
    }

    pub(in crate::session_window) fn surface_pointer(
        &mut self,
        point: POINT,
        button: Option<(ElementState, MouseButton)>,
    ) -> bool {
        let pressed = matches!(button, Some((ElementState::Pressed, _)));
        let Some((target, point)) = self.surface_target(point) else {
            if pressed {
                self.blur_surface();
            }
            self.surface_leave();
            return false;
        };
        if pressed && let Err(error) = self.focus_surface(target.id) {
            self.surface_failed(target.id, error);
            return true;
        }
        if self.surfaces.hover != Some(target.id) {
            self.configured.leave();
            self.surface_leave();
            self.surfaces.hover = Some(target.id);
        }
        let kind = if let Some((_, button)) = button {
            let (mask, down, up) = button_message(button);
            if pressed {
                self.surfaces.buttons |= mask;
                down
            } else {
                if self.surfaces.buttons & mask == 0 {
                    return true;
                }
                self.surfaces.buttons &= !mask;
                up
            }
        } else {
            WM_MOUSEMOVE
        };
        self.window.set_cursor(CursorIcon::Default);
        let keys = mouse_keys(self.surfaces.buttons, self.keys.mods);
        if let Err(error) = self.surfaces.pages[&target.id]
            .view
            .mouse(kind, keys, 0, point.x, point.y)
        {
            self.surface_failed(target.id, error);
        }
        true
    }

    pub(in crate::session_window) fn surface_wheel(
        &mut self,
        delta: MouseScrollDelta,
        point: POINT,
    ) -> bool {
        let Some((target, point)) = self.surface_target(point) else {
            return false;
        };
        let (x, y) = wheel_deltas(delta);
        let keys = mouse_keys(self.surfaces.buttons, self.keys.mods);
        for (kind, amount) in [(WM_MOUSEHWHEEL, x), (WM_MOUSEWHEEL, y)] {
            if amount != 0
                && let Err(error) = self.surfaces.pages[&target.id].view.mouse(
                    kind,
                    keys,
                    amount as u32,
                    point.x,
                    point.y,
                )
            {
                self.surface_failed(target.id, error);
                break;
            }
        }
        true
    }
}
