use super::WebViewTarget;
use crate::host::Host;
use crate::webview::{FocusEvent, WebView};
use anyhow::Result;
use laztty_session::PaneId;
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus},
    WindowsAndMessaging::IsChild,
};

impl Host {
    pub(super) fn update_webview_focus(&mut self, target: &WebViewTarget, events: Vec<FocusEvent>) {
        for event in events {
            match event {
                FocusEvent::GotFocus
                    if self.webview_focus.is_none()
                        && self.webview_focused()
                        && self
                            .webview_for(target)
                            .is_some_and(WebView::has_native_focus) =>
                {
                    if self.pane_webview(target).is_some_and(|web| web.interactive)
                        && self
                            .webview_for(target)
                            .and_then(WebView::placement)
                            .is_some()
                    {
                        self.set_webview_focus_target(Some(target));
                        self.notify_socket_focus(target, true);
                    } else {
                        self.restore_terminal_focus();
                    }
                }
                FocusEvent::LostFocus
                    if self.webview_focus.as_ref() == Some(target)
                        // SAFETY: `GetFocus` takes no parameters and returns the focused HWND or null.
                        && unsafe { GetFocus() } == self.hwnd =>
                {
                    self.restore_terminal_focus();
                }
                FocusEvent::MoveFocusRequested if self.webview_focus.as_ref() == Some(target) => {
                    self.restore_terminal_focus();
                }
                _ => (),
            }
        }
    }

    pub(in crate::host) fn webview_focused(&self) -> bool {
        // SAFETY: `self.hwnd` is live; `GetFocus`, `IsChild`, and `GetAncestor` safely accept any HWND.
        unsafe {
            let focus = GetFocus();
            focus != self.hwnd
                && (IsChild(self.hwnd, focus) != 0
                    || (self.webview_focus.is_some() && GetActiveWindow() == self.hwnd))
        }
    }

    pub(in crate::host) fn webview_accepts_keyboard(&self, target: &WebViewTarget) -> bool {
        self.webview_focus.as_ref() == Some(target)
            && self.webview_focused()
            && self
                .webview_for(target)
                .is_some_and(|view| view.has_native_focus() && view.placement().is_some())
    }

    fn set_webview_focus_target(&mut self, target: Option<&WebViewTarget>) {
        if self.webview_focus.as_ref() == target {
            return;
        }
        if let Some(previous) = self.webview_focus.take()
            && let Some(view) = self.webview_for(&previous)
        {
            self.shortcuts.borrow_mut().leader_deadline = None;
            view.set_input_focus(false);
        }
        self.webview_focus = target.cloned();
        if let Some(view) = target.and_then(|target| self.webview_for(target)) {
            view.set_input_focus(true);
        }
    }

    pub(in crate::host) fn restore_terminal_focus(&mut self) {
        let previous = self.webview_focus.clone();
        let pending = self
            .socket_webviews
            .requested_focus
            .take()
            .and_then(|mount| {
                self.socket_webviews
                    .mounts
                    .get(&mount)
                    .cloned()
                    .map(WebViewTarget::Socket)
            });
        self.restore_terminal_focus_native();
        if let Some(target) = previous.or(pending) {
            self.notify_socket_focus(&target, false);
        }
    }

    pub(in crate::host) fn restore_terminal_focus_native(&mut self) {
        let had_focus = self.webview_focused();
        self.set_webview_focus_target(None);
        if had_focus {
            // From this window's browser child to the terminal HWND. Do not
            // SAFETY: `self.hwnd` is the live foreground window handle on the GUI thread.
            unsafe { SetFocus(self.hwnd) };
        }
    }

    pub(super) fn clear_webview_focus(&mut self, target: &WebViewTarget) {
        if self.webview_focus.as_ref() == Some(target) {
            self.restore_terminal_focus();
        }
    }

    pub(super) fn focus_webview(&mut self, target: &WebViewTarget) -> Result<()> {
        let previous = self.webview_focus.clone();
        self.focus_webview_native(target)?;
        if self.webview_focus != previous {
            if let Some(previous) = previous
                && self.socket_focus_pane(&previous) != self.socket_focus_pane(target)
            {
                self.notify_socket_focus(&previous, false);
            }
            self.notify_socket_focus(target, true);
        }
        Ok(())
    }

    fn socket_focus_pane(&self, target: &WebViewTarget) -> Option<PaneId> {
        if let WebViewTarget::Socket(id) = target {
            self.socket_webviews
                .instances
                .get(id)
                .map(|web| web.pane.owner)
        } else {
            None
        }
    }

    pub(in crate::host) fn focus_webview_native(&mut self, target: &WebViewTarget) -> Result<()> {
        if (self.webview_focus.as_ref() != Some(target) || !self.webview_focused())
            && let Some(view) = self
                .webview_for(target)
                .filter(|view| view.placement().is_some())
        {
            let keys = self.shortcuts.borrow().printable_shortcuts();
            view.set_modal_shortcuts(&keys);
            view.focus()?;
            self.release_kitty_keys()?;
            self.set_webview_focus_target(Some(target));
            self.keyboard.reset_focus();
        }
        Ok(())
    }
}
