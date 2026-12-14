use super::{Document, HostCommand, Pane, Surface, keys, pixels};
use crate::webview::{AssetSource, NativePageEvent};
use laztty_core::{TerminalSession, WebviewChange};
use laztty_session::PaneId;
use laztty_surface::{
    CellSize, MountId, MountSpec, ServerEvent, WebviewAsset, WebviewCommand, WebviewEvent,
};
use std::{collections::HashMap, sync::Arc};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Sockets {
    pub(super) focused_view: Option<u64>,
    registrations: HashMap<String, Registration>,
    instances: HashMap<String, String>,
    mounts: HashMap<MountId, Mounted>,
}

struct Registration {
    owner: u64,
    asset: Option<Arc<AssetSource>>,
}

struct Mounted {
    document: Document,
    instance: String,
    bridged: bool,
}

impl Sockets {
    fn apply_focus(&mut self, focused: Option<MountId>, host: Option<&crate::surface_host::Host>) {
        for (key, m) in &mut self.mounts {
            let active = Some(*key) == focused;
            if m.document.focused != active {
                m.document.focused = active;
                m.document.focus_owner = self.focused_view.filter(|_| active);
                if let Some(host) = host {
                    let _ = host.send(HostCommand::Input {
                        id: m.document.id,
                        input: super::Input::Focus(active),
                    });
                }
            }
        }
    }

    pub(super) fn snapshot(
        &self,
        view: u64,
        pane: PaneId,
        placements: &[laztty_core::WebviewPlacement],
        budget: &mut usize,
        out: &mut Vec<Surface>,
    ) -> Vec<u64> {
        let mut visible = Vec::new();
        // Preserve terminal stacking order and only copy images for this
        // attachment's viewport. Hidden pages still run in the host.
        for placement in placements {
            if let Some(mount) = self.mounts.values().find(|m| m.instance == placement.id) {
                visible.push(mount.document.id);
                out.extend(mount.document.snapshot(
                    view,
                    pane,
                    Some(mount.instance.clone()),
                    budget,
                ));
            }
        }
        visible
    }
    pub(super) fn sizes(&self) -> Vec<(u64, CellSize)> {
        self.mounts
            .values()
            .map(|m| (m.document.id, m.document.size))
            .collect()
    }
    pub(super) fn document_mut(&mut self, id: u64) -> Option<&mut Document> {
        self.documents_mut().find(|doc| doc.id == id)
    }
    pub(super) fn documents_mut(&mut self) -> impl Iterator<Item = &mut Document> {
        self.mounts.values_mut().map(|m| &mut m.document)
    }
    fn mount(&self, id: u64) -> Option<MountId> {
        self.mounts
            .iter()
            .find_map(|(key, m)| (m.document.id == id).then_some(*key))
    }
    fn owns(&self, owner: u64, handle: &str) -> bool {
        self.registrations
            .get(handle)
            .is_some_and(|r| r.owner == owner)
    }
    fn owns_instance(&self, owner: u64, instance: &str) -> bool {
        self.instances
            .get(instance)
            .is_some_and(|handle| self.owns(owner, handle))
    }
    fn register(
        &mut self,
        terminal: &TerminalSession,
        handle: String,
        instance: String,
    ) -> Result<(), String> {
        if self.instances.contains_key(&instance) || !terminal.register_webview(&instance) {
            return Err(if terminal.exited() {
                "owner_gone"
            } else {
                "internal"
            }
            .into());
        }
        self.instances.insert(instance, handle);
        Ok(())
    }
}

impl Pane {
    pub(super) fn socket_state(&mut self, active: bool, visible: bool) {
        let previous = self.state.replace((active, visible));
        let Some(socket) = self.listener.socket_host() else {
            return;
        };
        if previous.map(|(_, v)| v) != Some(visible) {
            let _ = socket.set_visible(visible);
        }
        if previous.map(|(a, _)| a) != Some(active) {
            let _ = socket.set_active(active);
        }
    }
    pub(super) fn socket_event(&mut self, terminal: &TerminalSession, event: ServerEvent) {
        match event {
            ServerEvent::Registered {
                owner,
                handle,
                instance,
                directory,
                ready,
            } => {
                if ready.is_closed() {
                    return;
                }
                if self.sockets.registrations.contains_key(&handle) {
                    ready.complete(Err("internal".into()));
                    return;
                }
                let result = self.sockets.register(terminal, handle.clone(), instance);
                if result.is_ok() {
                    let asset = directory.map(|dir| Arc::new(AssetSource::Directory(dir)));
                    self.sockets
                        .registrations
                        .insert(handle, Registration { owner, asset });
                }
                ready.complete(result);
            }
            ServerEvent::NewInstance {
                owner,
                handle,
                instance,
                ready,
            } => {
                if !ready.is_closed() {
                    ready.complete(if self.sockets.owns(owner, &handle) {
                        self.sockets.register(terminal, handle, instance)
                    } else {
                        Err("unknown_handle".into())
                    });
                }
            }
            ServerEvent::Mount {
                owner,
                instance,
                rect,
            } if self.sockets.owns_instance(owner, &instance) => {
                let _ = terminal.mount_webview(&instance, rect.col, rect.row, rect.cols, rect.rows);
            }
            ServerEvent::Unmount { owner, instance }
                if self.sockets.owns_instance(owner, &instance) =>
            {
                terminal.unmount_webview(&instance);
            }
            ServerEvent::Unregister { owner, handle } if self.sockets.owns(owner, &handle) => {
                self.unregister(terminal, &handle)
            }
            ServerEvent::RemovePlacements { instances } => {
                for instance in instances {
                    terminal.unmount_webview(&instance);
                }
            }
            ServerEvent::Webview(event) => self.web_event(terminal, event),
            _ => (),
        }
    }

    fn unregister(&mut self, terminal: &TerminalSession, handle: &str) {
        self.sockets.registrations.remove(handle);
        self.sockets.instances.retain(|instance, key| {
            if key != handle {
                return true;
            }
            terminal.remove_webview(instance);
            false
        });
        let stale: Vec<_> = self
            .sockets
            .mounts
            .iter()
            .filter_map(|(mount, m)| {
                (!self.sockets.instances.contains_key(&m.instance)).then_some(*mount)
            })
            .collect();
        for mount in stale {
            self.unmount(mount);
        }
    }

    pub(super) fn disconnect_socket(&mut self, terminal: &TerminalSession, owner: u64) {
        let handles: Vec<_> = self
            .sockets
            .registrations
            .iter()
            .filter(|(_, r)| r.owner == owner)
            .map(|(key, _)| key.clone())
            .collect();
        for handle in handles {
            self.unregister(terminal, &handle);
        }
    }

    pub(super) fn drain_placements(&self, terminal: &TerminalSession) {
        if self.sockets.instances.is_empty() {
            return;
        }
        let Some(socket) = self.listener.socket_host() else {
            return;
        };
        for change in terminal.take_webview_changes() {
            let result = match change {
                WebviewChange::Mounted {
                    instance,
                    rows,
                    cols,
                } => socket.placement_mounted(&instance, rows, cols),
                WebviewChange::Unmounted { instance } => {
                    socket.placement_unmounted(instance.as_deref())
                }
                WebviewChange::Evicted { instances } => socket.placements_evicted(&instances),
            };
            if let Err(error) = result {
                tracing::warn!("surface placement: {error:#}");
            }
        }
    }

    fn unmount(&mut self, mount: MountId) {
        if let Some(m) = self.sockets.mounts.remove(&mount) {
            self.close(m.document.id);
        }
    }

    fn mount(
        &mut self,
        terminal: &TerminalSession,
        instance: String,
        mount: MountId,
        spec: MountSpec,
    ) {
        let handle = spec.handle().as_str();
        if self.sockets.instances.get(&instance).map(String::as_str) != Some(handle) {
            return;
        }
        let asset = self.sockets.registrations[handle].asset.clone();
        let prior = self
            .sockets
            .mounts
            .iter()
            .find_map(|(k, m)| (m.instance == instance).then_some(*k));
        if let Some(prior) = prior {
            if prior == mount {
                return;
            }
            self.unmount(prior);
        }
        let id = Self::next_document();
        let size = CellSize {
            rows: spec.size().rows,
            cols: spec.size().cols,
        };
        let document = Document::new(id, size, spec.interactive());
        self.sockets.mounts.insert(
            mount,
            Mounted {
                document,
                instance,
                bridged: spec.bridged(),
            },
        );
        if let Err(error) = self.send(HostCommand::Mount {
            id,
            spec,
            asset,
            size: pixels(size, self.cell),
        }) {
            tracing::warn!("start socket WebView: {error:#}");
            self.socket_failed(terminal, id);
        }
    }

    fn web_event(&mut self, terminal: &TerminalSession, event: WebviewEvent<()>) {
        match event {
            WebviewEvent::AssetRegistered { handle, asset } => {
                if let WebviewAsset::Inline(html) = asset
                    && let Some(r) = self.sockets.registrations.get_mut(handle.as_str())
                {
                    r.asset = Some(Arc::new(AssetSource::Inline(Arc::new(html))));
                }
            }
            WebviewEvent::AssetReleased { handle } => {
                if let Some(r) = self.sockets.registrations.get_mut(handle.as_str()) {
                    r.asset = None;
                }
            }
            WebviewEvent::Mounted {
                mount,
                instance,
                spec,
                ..
            } => self.mount(terminal, instance.to_string(), mount, spec),
            WebviewEvent::Resized { mount, size } => {
                if let Some(m) = self.sockets.mounts.get_mut(&mount) {
                    m.document.size = CellSize {
                        rows: size.rows,
                        cols: size.cols,
                    };
                    let cmd = HostCommand::Resize {
                        id: m.document.id,
                        size: pixels(m.document.size, self.cell),
                    };
                    let _ = self.send(cmd);
                }
            }
            WebviewEvent::Unmounted { mounts } => {
                for key in mounts {
                    self.unmount(key);
                }
            }
            WebviewEvent::FocusChanged { focused } => self.focus_changed(focused),
            WebviewEvent::ForwardKeysChanged { handle, keys } => {
                let targets: Vec<_> = self
                    .sockets
                    .mounts
                    .iter()
                    .filter(|(_, m)| self.sockets.instances[&m.instance] == handle.as_str())
                    .map(|(k, _)| *k)
                    .collect();
                for key in targets {
                    self.action(key, |id| HostCommand::ForwardKeys {
                        id,
                        keys: keys.clone(),
                    });
                }
            }
            WebviewEvent::PageReply {
                mount,
                page_req,
                outcome,
            } => self.action(mount, |id| HostCommand::Reply {
                id,
                page_req,
                outcome,
            }),
            WebviewEvent::PageEvent {
                mount,
                event,
                payload,
            } => self.action(mount, |id| HostCommand::Event { id, event, payload }),
            WebviewEvent::Navigate { mount, navigation } => {
                self.action(mount, |id| HostCommand::Navigate { id, navigation })
            }
        }
    }

    fn action(&mut self, mount: MountId, command: impl FnOnce(u64) -> HostCommand) {
        if let Some(m) = self.sockets.mounts.get(&mount)
            && let Err(error) = self.send(command(m.document.id))
        {
            tracing::warn!("socket page command: {error:#}");
        }
    }

    fn focus_changed(&mut self, focused: Option<MountId>) {
        if self
            .listener
            .socket_host()
            .is_some_and(|socket| socket.focus_matches(focused))
        {
            self.sockets.apply_focus(focused, self.host.as_ref());
        }
    }

    fn socket_command(&self, command: WebviewCommand) {
        if let Some(socket) = self.listener.socket_host()
            && let Err(error) = socket.command(command)
        {
            tracing::warn!("socket page event: {error:#}");
        }
    }

    pub(super) fn socket_focus(&self, id: u64, focused: bool) {
        if let Some(key) = self.sockets.mount(id)
            && (focused
                || self
                    .listener
                    .socket_host()
                    .is_some_and(|socket| socket.focus_matches(Some(key))))
        {
            self.socket_command(WebviewCommand::Focus {
                mount: focused.then_some(key),
            });
        }
    }

    pub(super) fn socket_ready(&self, id: u64) {
        if let Some(mount) = self.sockets.mount(id)
            && self.sockets.mounts[&mount].bridged
        {
            self.socket_command(WebviewCommand::Composited { mount });
        }
    }

    pub(super) fn socket_failed(&mut self, terminal: &TerminalSession, id: u64) {
        if let Some(mount) = self.sockets.mount(id) {
            terminal.unmount_webview(&self.sockets.mounts[&mount].instance);
            self.unmount(mount);
        }
    }

    pub(super) fn socket_exited(&mut self, terminal: &TerminalSession) {
        for (_, m) in self.sockets.mounts.drain() {
            terminal.unmount_webview(&m.instance);
        }
    }

    pub(super) fn socket_protocol(
        &self,
        terminal: &TerminalSession,
        id: u64,
        event: NativePageEvent,
    ) {
        let Some(mount) = self.sockets.mount(id) else {
            return;
        };
        let command = match event {
            NativePageEvent::Call {
                page_req,
                method,
                params,
            } => WebviewCommand::PageCall {
                mount,
                page_req,
                method,
                params,
            },
            NativePageEvent::Emit { event, payload } => WebviewCommand::PageEmit {
                mount,
                event,
                payload,
            },
            NativePageEvent::UrlChanged(url) => WebviewCommand::UrlChanged { mount, url },
            NativePageEvent::ForwardKey {
                chord,
                scan,
                repeats,
                text,
            } => {
                if self.sockets.mounts[&mount].document.focused
                    && let Err(error) = keys::forward(terminal, &chord, scan, repeats, text)
                {
                    tracing::warn!("forward WebView2 key: {error:#}");
                }
                return;
            }
        };
        self.socket_command(command);
    }
}
