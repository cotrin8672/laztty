use super::{AttachedWindow, Configured};
use crate::host::webview::{
    input::{button_message, mouse_keys, wheel_deltas},
    placement::pointer_in_viewport,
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

impl Configured {
    pub fn leave(&mut self) {
        if std::mem::take(&mut self.hover)
            && let Some(view) = self.view()
            && let Err(error) = view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
        {
            tracing::warn!("leave WebView2: {error:#}");
        }
    }

    pub fn cancel(&mut self) {
        if let Some(web) = &mut self.pane
            && let Err(error) = web.cancel_buttons()
        {
            tracing::warn!("cancel WebView2 input: {error:#}");
        }
        self.leave();
    }
}

impl AttachedWindow {
    pub(in crate::session_window) fn configured_point(&self, point: POINT) -> Option<POINT> {
        let (local, inside) = pointer_in_viewport(self.configured.presented?, point);
        let captured = self.configured.pane.as_ref()?.buttons != 0;
        (captured || (inside && !self.chrome.covers(point))).then_some(local)
    }

    pub(in crate::session_window) fn configured_pointer(
        &mut self,
        point: POINT,
        button: Option<(ElementState, MouseButton)>,
    ) -> bool {
        let pressed = matches!(button, Some((ElementState::Pressed, _)));
        let Some(point) = self.configured_point(point) else {
            self.configured.leave();
            if pressed {
                self.restore_terminal_focus();
            }
            return false;
        };
        // The last presented frame may still be visible after a failed present.
        if self
            .configured
            .view()
            .and_then(|view| view.placement())
            .is_none()
        {
            return true;
        }
        if let Err(error) = self.send_configured(point, button, pressed) {
            self.configured_failed(error);
        }
        true
    }

    fn send_configured(
        &mut self,
        point: POINT,
        button: Option<(ElementState, MouseButton)>,
        pressed: bool,
    ) -> Result<()> {
        if pressed && !self.configured.focused() {
            self.release_keys();
            if let Some(view) = self.configured.view() {
                view.set_modal_shortcuts(&self.shortcut.borrow().printable_shortcuts());
                view.focus()?;
                view.set_input_focus(true);
            }
            self.configured.focused = true;
        }
        let Some(web) = self.configured.pane.as_mut() else {
            return Ok(());
        };
        let Some(view) = &web.view else { return Ok(()) };
        let message = if let Some((_, button)) = button {
            let (mask, down, up) = button_message(button);
            if pressed {
                web.buttons |= mask;
                down
            } else {
                if web.buttons & mask == 0 {
                    return Ok(());
                }
                web.buttons &= !mask;
                up
            }
        } else {
            WM_MOUSEMOVE
        };
        self.configured.hover = true;
        self.window.set_cursor(CursorIcon::Default);
        view.mouse(
            message,
            mouse_keys(web.buttons, self.keys.mods),
            0,
            point.x,
            point.y,
        )
    }

    pub(in crate::session_window) fn configured_wheel(
        &mut self,
        delta: MouseScrollDelta,
        point: POINT,
    ) -> bool {
        if !self.configured.focused() {
            return false;
        }
        let Some(point) = self.configured_point(point) else {
            return false;
        };
        let Some(web) = &self.configured.pane else {
            return false;
        };
        let Some(view) = &web.view else {
            return false;
        };
        let (x, y) = wheel_deltas(delta);
        for (message, amount) in [(WM_MOUSEHWHEEL, x), (WM_MOUSEWHEEL, y)] {
            if amount != 0
                && let Err(error) = view.mouse(
                    message,
                    mouse_keys(web.buttons, self.keys.mods),
                    amount as u32,
                    point.x,
                    point.y,
                )
            {
                self.configured_failed(error);
                break;
            }
        }
        true
    }
}
