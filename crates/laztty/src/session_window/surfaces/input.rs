use super::{AttachedWindow, Id, Surfaces, Target};
use crate::{
    host::webview::{
        input::{button_message, mouse_keys, mouse_message, wheel_events},
        placement::pointer_in_viewport,
    },
    session_wire::Command,
};
use anyhow::Result;
use laztty_terminal_api::MouseButton;
use windows_sys::Win32::{Foundation::POINT, UI::Controls::WM_MOUSELEAVE};
use winit::{
    event::{ElementState, MouseScrollDelta},
    window::CursorIcon,
};

mod keyboard;
#[cfg(test)]
mod tests;

fn cancel_buttons(held: &mut u32, mut release: impl FnMut(u32, u32)) {
    let mut buttons = std::mem::take(held);
    for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
        let (mask, _, kind) = button_message(button);
        if buttons & mask != 0 {
            buttons &= !mask;
            release(kind, buttons);
        }
    }
}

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
            .filter(|t| !captured || Some(t.id) == self.focused)
            .find_map(|target| {
                let (local, inside) = pointer_in_viewport(target.placement, point);
                let occupied = target.tiles.is_empty()
                    || target.tiles.iter().any(|tile| {
                        (tile.left..tile.right).contains(&local.x)
                            && (tile.top..tile.bottom).contains(&local.y)
                    });
                (captured || (inside && occupied)).then(|| (target.clone(), local))
            })
    }
}

impl AttachedWindow {
    pub(in crate::session_window) fn surface_target(
        &self,
        point: POINT,
    ) -> Option<(Target, POINT)> {
        if !self.show_surfaces() || (self.visual.surfaces.buttons == 0 && self.chrome.covers(point))
        {
            return None;
        }
        self.visual.surfaces.hit(point)
    }

    pub(in crate::session_window) fn surface_pane_changed(&mut self) {
        let (blur, leave) = self.visual.surfaces.pane_changed(self.active_terminal());
        if blur {
            self.blur_surface();
        }
        if leave {
            self.surface_leave();
        }
    }

    pub(in crate::session_window) fn surface_leave(&mut self) {
        if let Some(id) = self.visual.surfaces.hover.take()
            && let Some(page) = self.visual.surfaces.pages.get(&id)
            && let Err(error) = page.view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
        {
            tracing::warn!("leave Orzma CEF: {error:#}");
        }
    }

    #[track_caller]
    pub(in crate::session_window) fn surface_cancel_drag(&mut self) {
        let surfaces = &mut self.visual.surfaces;
        if surfaces.buttons != 0 {
            tracing::debug!(target: "laztty::webview_input",
                pid = std::process::id(), buttons = surfaces.buttons, from = %std::panic::Location::caller(),
                "cancel captured WebView buttons");
            let page = surfaces.focused.and_then(|id| surfaces.pages.get(&id));
            cancel_buttons(&mut surfaces.buttons, |kind, buttons| {
                if let Some(page) = page {
                    let _ = page.view.mouse(kind, buttons, 0, -1, -1);
                }
            });
        }
        self.surface_leave();
    }

    #[track_caller]
    pub(in crate::session_window) fn blur_surface(&mut self) {
        if self.visual.surfaces.focused.is_none() {
            return;
        }
        self.surface_cancel_drag();
        self.release_page_keys();
        self.window.set_ime_allowed(true);
        self.shortcut.borrow_mut().leader_deadline = None;
        if let Some(id) = self.visual.surfaces.focused.take()
            && let Some(page) = self.visual.surfaces.pages.get(&id)
        {
            page.view.set_input_focus(false);
        }
    }

    pub(super) fn focus_surface(&mut self, id: Id) -> Result<()> {
        if self.visual.surfaces.focused == Some(id)
            && (self.visual.surfaces.focused() || self.visual.surfaces.captured())
        {
            return Ok(());
        }
        if !self.show_surfaces() || !self.visual.surfaces.accepts(id) {
            return Ok(());
        }
        self.release_keys();
        self.blur_surface();
        if self.active_pane() != Some(id.0) {
            self.send(Command::FocusPane(id.0));
        }
        self.visual.surfaces.pages[&id].view.focus()?;
        // OSR has no native child IME context. Keep preedit out of the terminal.
        self.window.set_ime_allowed(false);
        self.visual.surfaces.focused = Some(id);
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
        if self.visual.surfaces.hover != Some(target.id) {
            self.surface_leave();
            self.visual.surfaces.hover = Some(target.id);
        }
        let Some(kind) = mouse_message(&mut self.visual.surfaces.buttons, button) else {
            return true;
        };
        self.window.set_cursor(CursorIcon::Default);
        let keys = mouse_keys(self.visual.surfaces.buttons, self.keys.mods);
        if let Err(error) = self.visual.surfaces.pages[&target.id]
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
        let keys = mouse_keys(self.visual.surfaces.buttons, self.keys.mods);
        for (kind, amount) in wheel_events(delta) {
            if let Err(error) = self.visual.surfaces.pages[&target.id]
                .view
                .mouse(kind, keys, amount, point.x, point.y)
            {
                self.surface_failed(target.id, error);
                break;
            }
        }
        true
    }
}
