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
    fn point(&self, point: POINT, obscured: impl FnOnce() -> bool) -> Option<POINT> {
        let (local, inside) = pointer_in_viewport(self.presented?, point);
        let captured = self.pane.as_ref()?.buttons != 0;
        (captured || (inside && !obscured())).then_some(local)
    }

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

fn mouse_message(buttons: &mut u32, button: Option<(ElementState, MouseButton)>) -> Option<u32> {
    let Some((state, button)) = button else {
        return Some(WM_MOUSEMOVE);
    };
    let (mask, down, up) = button_message(button);
    if state == ElementState::Pressed {
        *buttons |= mask;
        Some(down)
    } else if *buttons & mask != 0 {
        *buttons &= !mask;
        Some(up)
    } else {
        None
    }
}

impl AttachedWindow {
    pub(in crate::session_window) fn configured_point(&self, point: POINT) -> Option<POINT> {
        self.configured.point(point, || self.chrome.covers(point))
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
        let Some(message) = mouse_message(&mut web.buttons, button) else {
            return Ok(());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{host::webview::PaneWebView, webview::Placement};
    use windows::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN,
    };

    #[test]
    fn capture_crosses_clip_and_chrome_until_last_button_or_cancellation() {
        let mut web = Configured {
            pane: Some(PaneWebView::new(3)),
            presented: Some(Placement {
                bounds: RECT {
                    left: 20,
                    top: 10,
                    right: 100,
                    bottom: 70,
                },
                clip: RECT {
                    left: 0,
                    top: 5,
                    right: 80,
                    bottom: 60,
                },
            }),
            ..Default::default()
        };
        let edge = POINT { x: 20, y: 15 };
        let outside = POINT { x: 20, y: 14 };
        assert!(web.point(edge, || false).is_some());
        assert!(web.point(edge, || true).is_none());
        assert!(web.point(outside, || false).is_none());
        let button = |web: &mut Configured, state, button| {
            mouse_message(
                &mut web.pane.as_mut().unwrap().buttons,
                Some((state, button)),
            )
        };
        use ElementState::{Pressed, Released};
        use MouseButton::{Left, Right};
        assert_eq!(button(&mut web, Released, Left), None);
        assert_eq!(button(&mut web, Pressed, Left), Some(WM_LBUTTONDOWN));
        assert_eq!(button(&mut web, Pressed, Right), Some(WM_RBUTTONDOWN));
        assert_eq!(button(&mut web, Released, Left), Some(WM_LBUTTONUP));
        let local = web.point(outside, || true).unwrap();
        assert_eq!((local.x, local.y), (0, 4));
        web.hover = true;
        web.cancel();
        assert!(!web.hover);
        assert!(web.point(outside, || false).is_none());
        assert_eq!(button(&mut web, Released, Right), None);
    }
}
