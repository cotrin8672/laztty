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
                    if !self.webviews.has_focus()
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
                    if self.webviews.is_focused(target)
                        // SAFETY: `GetFocus` takes no parameters and returns the focused HWND or null.
                        && unsafe { GetFocus() } == self.hwnd =>
                {
                    self.restore_terminal_focus();
                }
                FocusEvent::MoveFocusRequested if self.webviews.is_focused(target) => {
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
                    || (self.webviews.has_focus() && GetActiveWindow() == self.hwnd))
        }
    }

    pub(in crate::host) fn webview_accepts_keyboard(&self, target: &WebViewTarget) -> bool {
        self.webviews.is_focused(target)
            && self.webview_focused()
            && self
                .webview_for(target)
                .is_some_and(|view| view.has_native_focus() && view.placement().is_some())
    }

    fn set_webview_focus_target(&mut self, target: Option<&WebViewTarget>) {
        let Some(previous) = self.webviews.replace_focus(target) else {
            return;
        };
        if let Some(previous) = previous
            && let Some(view) = self.webview_for(&previous)
        {
            self.shortcuts.borrow_mut().leader_deadline = None;
            view.set_input_focus(false);
        }
        if let Some(view) = target.and_then(|target| self.webview_for(target)) {
            view.set_input_focus(true);
        }
    }

    pub(in crate::host) fn restore_terminal_focus(&mut self) {
        let previous = self.webviews.focus().cloned();
        let pending = self
            .webviews
            .socket
            .requested_focus
            .take()
            .and_then(|mount| {
                self.webviews
                    .socket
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
        if self.webviews.is_focused(target) {
            self.restore_terminal_focus();
        }
    }

    pub(super) fn focus_webview(&mut self, target: &WebViewTarget) -> Result<()> {
        let previous = self.webviews.focus().cloned();
        self.focus_webview_native(target)?;
        if self.webviews.focus() != previous.as_ref() {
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
            self.webviews
                .socket
                .instances
                .get(id)
                .map(|web| web.pane.owner)
        } else {
            None
        }
    }

    pub(in crate::host) fn focus_webview_native(&mut self, target: &WebViewTarget) -> Result<()> {
        if (!self.webviews.is_focused(target) || !self.webview_focused())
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
