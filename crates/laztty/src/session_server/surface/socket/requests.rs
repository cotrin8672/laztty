use super::super::{keys, pages::Connection};
use super::{MountId, PagePush, Pane, WebviewCommand};
use crate::{
    session_wire::{PageAction, PageRequest},
    webview::NativePageEvent,
};
use anyhow::Result;
use laztty_core::TerminalSession;
use std::sync::Arc;

impl Pane {
    pub(in crate::session_server::surface) fn detach(&mut self, view: u64) {
        let Some(socket) = self.listener.socket_host() else {
            return;
        };
        for (&mount, m) in &mut self.sockets.mounts {
            if let Some(mut page) = m.pages.remove(&view) {
                page.close(socket, mount);
                m.sync_focusable(socket, self.sockets.focused_view);
            }
        }
        self.release_focus(view);
    }

    pub(in crate::session_server::surface) fn release_focus(&mut self, view: u64) {
        // The socket applies a click synchronously. FocusChanged can still
        // be queued when a subsequent command switches panes or detaches.
        if self.sockets.focused_view == Some(view) {
            self.sockets.focused = None;
            if let Some(socket) = self.listener.socket_host()
                && !socket.focus_matches(None)
            {
                let _ = socket.command(WebviewCommand::Focus { mount: None });
            }
        }
    }

    pub(super) fn focus_changed(&mut self, focused: Option<MountId>) {
        let Some(socket) = self
            .listener
            .socket_host()
            .filter(|s| s.focus_matches(focused))
        else {
            return;
        };
        let next = self
            .sockets
            .focused_view
            .zip(focused)
            .filter(|(view, mount)| {
                self.sockets.mounts.get(mount).is_some_and(|m| {
                    m.interactive && m.pages.get(view).is_some_and(|p| p.ready && p.visible)
                })
            });
        if self.sockets.focused != next {
            if let Some((view, mount)) = self.sockets.focused.take()
                && let Some(page) = self
                    .sockets
                    .mounts
                    .get(&mount)
                    .and_then(|m| m.pages.get(&view))
            {
                page.push(PagePush::Focus(false));
            }
            self.sockets.focused = next;
            if let Some((view, mount)) = next {
                self.sockets.mounts[&mount].pages[&view].push(PagePush::Focus(true));
            }
        }
        if focused.is_some() && next.is_none() {
            let _ = socket.command(WebviewCommand::Focus { mount: None });
        }
    }

    pub(in crate::session_server::surface) fn request(
        &mut self,
        terminal: &TerminalSession,
        view: u64,
        subscriber: &Arc<Connection>,
        foreground: bool,
        request: PageRequest,
    ) -> Result<()> {
        let Some(socket) = self.listener.socket_host() else {
            return Ok(());
        };
        let Some((&mount, m)) = self
            .sockets
            .mounts
            .iter_mut()
            .find(|(_, m)| m.id == request.id)
        else {
            return Ok(());
        };
        // Only an attachment for which a snapshot included this mount has a slot.
        let Some(page) = m.pages.get_mut(&view) else {
            return Ok(());
        };
        if !page.bind(socket, mount, subscriber, &request) {
            return Ok(());
        }
        let focused =
            self.sockets.focused == Some((view, mount)) && socket.focus_matches(Some(mount));
        let can_input = foreground && page.visible && page.ready && m.interactive;
        let command = match request.action {
            PageAction::Closed => {
                page.close(socket, mount);
                m.sync_focusable(socket, self.sockets.focused_view);
                if !focused {
                    return Ok(());
                }
                WebviewCommand::Focus { mount: None }
            }
            PageAction::Ready => {
                page.ready = true;
                m.sync_focusable(socket, self.sockets.focused_view);
                if m.composited || !m.spec.bridged() {
                    return Ok(());
                }
                m.composited = true;
                crate::logging::webview_bootstrap(&m.instance, "server_ready_received");
                socket.command(WebviewCommand::Composited { mount })?;
                crate::logging::webview_bootstrap(&m.instance, "server_composited");
                return Ok(());
            }
            PageAction::Focus(true) if can_input => WebviewCommand::Focus { mount: Some(mount) },
            PageAction::Focus(false) if focused => WebviewCommand::Focus { mount: None },
            PageAction::Asset { request, url } => {
                let handle = m.spec.handle().as_str();
                let asset = self
                    .sockets
                    .registrations
                    .get(handle)
                    .and_then(|r| r.asset.as_ref());
                page.asset(asset, handle, request, url);
                return Ok(());
            }
            PageAction::Protocol(NativePageEvent::Call {
                page_req,
                method,
                params,
            }) => {
                if m.spec.bridged() {
                    page.call(socket, mount, page_req, method, params);
                } else {
                    page.push(PagePush::Reply {
                        page_req,
                        outcome: Err("bridge_disabled".into()),
                    });
                }
                return Ok(());
            }
            PageAction::Protocol(NativePageEvent::Emit { event, payload }) if m.spec.bridged() => {
                WebviewCommand::PageEmit {
                    mount,
                    event,
                    payload,
                }
            }
            PageAction::Protocol(NativePageEvent::UrlChanged(url))
                if foreground && page.visible && m.spec.bridged() =>
            {
                WebviewCommand::UrlChanged { mount, url }
            }
            PageAction::Protocol(NativePageEvent::ForwardKey {
                chord,
                scan,
                repeats,
                text,
            }) if focused && can_input && m.keys.contains(&chord) => {
                return keys::forward(terminal, &chord, scan, repeats, text);
            }
            _ => return Ok(()),
        };
        socket.command(command)
    }
}
