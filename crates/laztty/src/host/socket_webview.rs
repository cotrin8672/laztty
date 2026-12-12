use super::{Host, ShortcutState, Wake, socket_protocol::SocketMount, webview::PaneWebView};
use crate::webview::{AssetSource, WebView};
use anyhow::Result;
use laztty_core::TerminalSession;
use laztty_session::PaneId;
use laztty_surface::{CellRect, MountId};
use std::{
    collections::{HashMap, hash_map::Entry},
    rc::Rc,
};

#[derive(Default)]
pub(super) struct SocketWebViews {
    pub(super) registrations: HashMap<Rc<str>, SocketRegistration>,
    pub(super) instances: HashMap<Rc<str>, SocketInstance>,
    pub(super) mounts: HashMap<(PaneId, MountId), Rc<str>>,
    pub(super) requested_focus: Option<(PaneId, MountId)>,
}

pub(super) struct SocketRegistration {
    pub(super) pane: PaneId,
    pub(super) owner: u64,
    pub(super) asset: Option<std::sync::Arc<AssetSource>>,
}

pub(super) struct SocketInstance {
    pub(super) pane: PaneWebView,
    pub(super) handle: Rc<str>,
    pub(super) mount: Option<SocketMount>,
}

impl SocketRegistration {
    fn owns(&self, pane: PaneId, owner: u64) -> bool {
        self.pane == pane && self.owner == owner
    }
}

impl Host {
    pub(super) fn register_socket_webview(
        &mut self,
        handle: String,
        instance: String,
        registration: SocketRegistration,
    ) -> std::result::Result<(), String> {
        if self
            .webviews
            .socket
            .registrations
            .contains_key(handle.as_str())
        {
            return Err("internal".into());
        }
        let handle: Rc<str> = handle.into();
        self.register_socket_instance(instance, registration.pane, handle.clone())?;
        self.webviews
            .socket
            .registrations
            .insert(handle, registration);
        Ok(())
    }

    pub(super) fn new_socket_instance(
        &mut self,
        pane: PaneId,
        owner: u64,
        handle: &str,
        instance: String,
    ) -> std::result::Result<(), String> {
        let handle = self
            .webviews
            .socket
            .registrations
            .get_key_value(handle)
            .filter(|(_, registration)| registration.owns(pane, owner))
            .map(|(handle, _)| handle.clone())
            .ok_or("unknown_handle")?;
        self.register_socket_instance(instance, pane, handle)
    }

    fn register_socket_instance(
        &mut self,
        instance: String,
        pane: PaneId,
        handle: Rc<str>,
    ) -> std::result::Result<(), String> {
        let session = self.session.session(pane).ok_or("owner_gone")?;
        if let Entry::Vacant(entry) = self.webviews.socket.instances.entry(instance.into())
            && session.register_webview(entry.key())
        {
            entry.insert(SocketInstance {
                pane: PaneWebView::new(pane),
                handle,
                mount: None,
            });
            Ok(())
        } else if session.exited() {
            Err("owner_gone".into())
        } else {
            Err("internal".into())
        }
    }

    fn owned_socket_webview_session(
        &self,
        pane: PaneId,
        owner: u64,
        instance: &str,
    ) -> Option<&TerminalSession> {
        let web = self.webviews.socket.instances.get(instance)?;
        let registration = self.webviews.socket.registrations.get(&web.handle)?;
        if registration.owns(pane, owner) {
            self.session.session(pane)
        } else {
            None
        }
    }

    pub(super) fn mount_socket_webview(
        &mut self,
        pane: PaneId,
        owner: u64,
        instance: &str,
        rect: CellRect,
    ) {
        if let Some(session) = self.owned_socket_webview_session(pane, owner, instance)
            && session
                .mount_webview(instance, rect.col, rect.row, rect.cols, rect.rows)
                .is_ok()
        {
            self.drain_socket_placements();
            self.invalidate();
        }
    }

    pub(super) fn unmount_socket_webview(&mut self, pane: PaneId, owner: u64, instance: &str) {
        if let Some(session) = self.owned_socket_webview_session(pane, owner, instance)
            && session.unmount_webview(instance)
        {
            self.drain_socket_placements();
            self.place_webview((self.size.0, self.size.1));
            self.invalidate();
        }
    }

    pub(super) fn unregister_socket_webview(&mut self, pane: PaneId, owner: u64, handle: &str) {
        if self
            .webviews
            .socket
            .registrations
            .get(handle)
            .is_some_and(|registration| registration.owns(pane, owner))
        {
            self.drop_socket_registration(handle);
        }
    }

    pub(super) fn socket_webview_disconnected(&mut self, pane: PaneId, owner: u64) {
        self.drop_socket_registrations(|_, registration| registration.owns(pane, owner));
    }

    pub(super) fn prune_socket_webview_panes(&mut self, closed: &[PaneId]) {
        self.drop_socket_registrations(|_, registration| closed.contains(&registration.pane));
    }

    pub(super) fn advance_hidden_socket_webview(&mut self) {
        if self.window.is_minimized() == Some(true) && !self.webviews.socket.instances.is_empty() {
            // Minimized panes do not take snapshots to rearm output wakes. Inactive
            // panes have already been acknowledged by the multiplexer.
            if let Some(session) = self.session.session(self.session.active_id()) {
                session.acknowledge_redraw();
            }
            self.place_webview_in_cells((0, 0), Vec::new(), None);
        }
    }

    pub(super) fn start_socket_webview(&mut self, id: &str) -> Result<()> {
        let Some(web) = self.webviews.socket.instances.get_mut(id) else {
            return Ok(());
        };
        if web.pane.view.is_none()
            && let Some(mount) = &web.mount
        {
            let registration = &self.webviews.socket.registrations[&web.handle];
            let overlay = self.renderer.add_terminal_webview()?;
            let proxy = self.output_proxy.clone();
            let mut view = WebView::start_protocol(
                self.hwnd,
                overlay,
                &mount.spec,
                registration.asset.clone(),
                move || {
                    let _ = proxy.send_event(Wake::WebView);
                },
            )?;
            view.resize_hidden(mount.viewport_size(self.renderer.cell_size()))?;
            ShortcutState::bind_webview(&self.shortcuts, &view);
            web.pane.view = Some(view);
        }
        Ok(())
    }

    pub(super) fn socket_webview_failed(&mut self, id: &Rc<str>, error: anyhow::Error) {
        tracing::error!("registered WebView2: {error:#}");
        if let Some(web) = self.webviews.socket.instances.get(id) {
            let pane = web.pane.owner;
            if let Some(mount) = &web.mount {
                self.end_socket_mount(pane, mount.id);
            }
            if let Some(session) = self.session.session(pane) {
                session.unmount_webview(id);
            }
        }
        self.drain_socket_placements();
        self.invalidate();
    }

    fn drop_socket_registration(&mut self, handle: &str) {
        let Some(registration) = self.webviews.socket.registrations.remove(handle) else {
            return;
        };
        let ids: Vec<_> = self
            .webviews
            .socket
            .instances
            .iter()
            .filter(|(_, web)| web.handle.as_ref() == handle)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(mount) = self
                .webviews
                .socket
                .instances
                .get(&id)
                .and_then(|web| web.mount.as_ref())
            {
                self.end_socket_mount(registration.pane, mount.id);
            }
            self.webviews.socket.instances.remove(&id);
            if let Some(session) = self.session.session(registration.pane) {
                session.remove_webview(&id);
            }
        }
        self.invalidate();
    }

    fn drop_socket_registrations(&mut self, matches: impl Fn(&Self, &SocketRegistration) -> bool) {
        let handles: Vec<_> = self
            .webviews
            .socket
            .registrations
            .iter()
            .filter(|(_, registration)| matches(self, registration))
            .map(|(handle, _)| handle.clone())
            .collect();
        for handle in handles {
            self.drop_socket_registration(&handle);
        }
    }

    pub(super) fn close_socket_webviews(&mut self) {
        self.drop_socket_registrations(|_, _| true);
    }
}
