use super::assets::AssetSource;
use super::{Pane, Surface, pages::Slot};
use crate::session_wire::PagePush;
use laztty_core::{Frame, TerminalSession};
use laztty_session::PaneId;
use laztty_surface::{
    ForwardChord, MountId, MountSpec, Navigation, PageOutcome, PlacementReady, ServerEvent,
    WebviewAsset, WebviewCommand, WebviewEvent,
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

mod requests;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Sockets {
    pub(super) focused_view: Option<u64>,
    focused: Option<(u64, MountId)>,
    registrations: HashMap<String, Registration>,
    instances: HashMap<String, String>,
    pub(super) mounts: HashMap<MountId, Mounted>,
}

pub(super) struct Registration {
    pub(super) owner: u64,
    pub(super) interactive: bool,
    asset: Option<Arc<AssetSource>>,
}

pub(super) struct Mounted {
    id: u64,
    pub(super) instance: String,
    pub(super) spec: MountSpec,
    pub(super) interactive: bool,
    url: Option<String>,
    keys: Vec<ForwardChord>,
    pages: HashMap<u64, Slot>,
    composited: bool,
    focusable: bool,
}

impl Mounted {
    fn sync_focusable(&mut self, socket: &laztty_surface::SocketHost, target: Option<u64>) {
        let enabled = target
            .and_then(|id| self.pages.get(&id))
            .is_some_and(|p| p.ready && p.visible);
        if enabled != self.focusable {
            match socket.set_focusable(&self.instance, enabled) {
                Ok(()) => self.focusable = enabled,
                Err(error) => tracing::warn!("update Orzma focus: {error:#}"),
            }
        }
    }
}

impl Sockets {
    pub(super) fn snapshot(
        &mut self,
        view: u64,
        pane: PaneId,
        frame: Option<&Frame>,
        cell: (u32, u32),
        socket: &laztty_surface::SocketHost,
        out: &mut Vec<Surface>,
    ) {
        for m in self.mounts.values_mut() {
            let placement = frame.and_then(|f| f.webviews.iter().find(|p| p.id == m.instance));
            m.pages.entry(view).or_default().visible = frame
                .zip(placement)
                .is_some_and(|(f, p)| p.intersects((f.cols, f.rows), cell, f.scroll_fraction));
            m.sync_focusable(socket, self.focused_view);
            out.push(Surface {
                pane,
                id: m.id,
                instance: m.instance.clone(),
                spec: m.spec.clone(),
                apc_offline: false,
                interactive: placement.map_or(m.interactive, |p| {
                    m.spec.interactive() && p.interactive.unwrap_or(true)
                }),
                url: m.url.clone(),
                keys: m.keys.clone(),
            });
        }
    }

    pub(super) fn has_registrations(&self) -> bool {
        !self.instances.is_empty()
    }

    pub(super) fn mounted(&self, instance: &str) -> bool {
        self.mounts.values().any(|m| m.instance == instance)
    }

    pub(super) fn registration(&self, instance: &str) -> Option<&Registration> {
        self.registrations.get(self.instances.get(instance)?)
    }

    fn owns(&self, owner: u64, handle: &str) -> bool {
        self.registrations
            .get(handle)
            .is_some_and(|r| r.owner == owner)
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

    fn forward_keys(&mut self, handle: &str, keys: &[ForwardChord]) {
        for m in self
            .mounts
            .values_mut()
            .filter(|m| m.spec.handle().as_str() == handle)
        {
            m.keys = keys.to_vec();
            for page in m.pages.values() {
                page.push(PagePush::ForwardKeys(m.keys.clone()));
            }
        }
    }

    fn page_reply(&mut self, mount: MountId, page_req: &str, outcome: PageOutcome) {
        if let Some(m) = self.mounts.get_mut(&mount) {
            let mut result = Some(outcome);
            for page in m.pages.values_mut() {
                page.reply(page_req, &mut result);
            }
        }
    }

    fn page_event(&self, mount: MountId, event: &str, payload: &serde_json::Value) {
        if let Some(m) = self.mounts.get(&mount).filter(|m| m.spec.bridged()) {
            for page in m.pages.values() {
                page.push(PagePush::Event {
                    event: event.into(),
                    payload: payload.clone(),
                });
            }
        }
    }

    // Only an explicit destination changes the next attachment's start URL.
    // History commands belong to the current foreground page.
    fn navigate(&mut self, mount: MountId, navigation: Navigation) -> bool {
        let Some(m) = self.mounts.get_mut(&mount) else {
            return false;
        };
        if let Navigation::To(url) = &navigation {
            m.url = Some(url.clone());
            for page in m.pages.values() {
                page.push(PagePush::Navigate(navigation.clone()));
            }
            return true;
        }
        if let Some(page) = self
            .focused_view
            .and_then(|view| m.pages.get(&view))
            .filter(|p| p.visible && p.ready)
        {
            page.push(PagePush::Navigate(navigation));
        }
        false
    }

    fn unmount(&mut self, mount: MountId) {
        self.mounts.remove(&mount);
        if self.focused.is_some_and(|(_, key)| key == mount) {
            self.focused = None;
        }
    }

    fn mount(
        &mut self,
        terminal: &TerminalSession,
        instance: String,
        mount: MountId,
        spec: MountSpec,
    ) {
        let Some(registration) = self.registration(&instance) else {
            return;
        };
        if self.instances[&instance] != spec.handle().as_str()
            || registration.interactive != spec.interactive()
        {
            return;
        }
        if let Some(prior) = self
            .mounts
            .iter()
            .find_map(|(k, m)| (m.instance == instance).then_some(*k))
        {
            if prior == mount {
                return;
            }
            self.unmount(prior);
        }
        // A recovered job and its replacement shell can share a pane ID.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let interactive =
            spec.interactive() && terminal.webview_interactive(&instance).unwrap_or(true);
        crate::logging::webview_bootstrap(&instance, "server_mount_accepted");
        self.mounts.insert(
            mount,
            Mounted {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                instance,
                interactive,
                keys: spec.forward_keys().to_vec(),
                spec,
                url: None,
                pages: HashMap::new(),
                composited: false,
                focusable: false,
            },
        );
    }
}

impl Pane {
    pub(super) fn socket_state(&mut self, focused: Option<u64>, active: bool) {
        let visible = focused.is_some();
        let previous = self.state.replace((active, visible));
        let Some(socket) = self.listener.socket_host() else {
            return;
        };
        if self.sockets.focused_view != focused {
            self.sockets.focused_view = focused;
            for m in self.sockets.mounts.values_mut() {
                m.sync_focusable(socket, focused);
            }
            if self.sockets.focused.is_some() {
                let _ = socket.command(WebviewCommand::Focus { mount: None });
            }
        }
        if previous.map(|(_, v)| v) != Some(visible) {
            let _ = socket.set_visible(visible);
        }
        if previous.map(|(a, _)| a) != Some(active) {
            let _ = socket.set_active(active);
        }
    }

    // Legacy socket mounts have no result channel. Both extended commands
    // must win admission before touching the terminal, then publish once.
    fn apply_placement(
        &mut self,
        terminal: &TerminalSession,
        ready: Option<PlacementReady>,
        apply: impl FnOnce(&Self) -> Result<(), String>,
    ) -> bool {
        let accepted = match ready {
            Some(ready) => {
                let Some(accepted) = ready.accept() else {
                    return false;
                };
                Some(accepted)
            }
            None => None,
        };
        let result = apply(self);
        if result.is_ok() {
            self.drain_placements(terminal);
        }
        if let Some(accepted) = accepted {
            accepted.complete(result);
        }
        true
    }

    pub(super) fn socket_event(&mut self, terminal: &TerminalSession, event: ServerEvent) -> bool {
        match event {
            ServerEvent::Registered {
                owner,
                handle,
                instance,
                directory,
                interactive,
                ready,
            } => {
                if ready.is_closed() {
                    return false;
                }
                if self.sockets.registrations.contains_key(&handle) {
                    ready.complete(Err("internal".into()));
                    return false;
                }
                let result = self.sockets.register(terminal, handle.clone(), instance);
                if result.is_ok() {
                    let asset = directory.map(|dir| Arc::new(AssetSource::Directory(dir)));
                    self.sockets.registrations.insert(
                        handle,
                        Registration {
                            owner,
                            asset,
                            interactive,
                        },
                    );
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
                size,
                layout,
                ready,
            } => {
                return self.apply_placement(terminal, ready, |pane| {
                    pane.place(terminal, owner, &instance, size, layout)
                });
            }
            ServerEvent::Update {
                owner,
                instance,
                update,
                ready,
            } => {
                return self.apply_placement(terminal, Some(ready), |pane| {
                    pane.update(terminal, owner, &instance, update)
                });
            }
            ServerEvent::Unmount { owner, instance }
                if self
                    .sockets
                    .registration(&instance)
                    .is_some_and(|r| r.owner == owner) =>
            {
                terminal.unmount_webview(&instance);
                self.drain_placements(terminal);
            }
            ServerEvent::Unregister { owner, handle } if self.sockets.owns(owner, &handle) => {
                self.unregister(terminal, &handle)
            }
            ServerEvent::RemovePlacements { instances } => {
                for instance in instances {
                    terminal.unmount_webview(&instance);
                }
                self.drain_placements(terminal);
            }
            ServerEvent::Disconnected { owner } => self.disconnect_socket(terminal, owner),
            ServerEvent::Webview(event) => return self.web_event(terminal, event),
            _ => return false,
        }
        true
    }

    pub(super) fn clear_registrations(&mut self, terminal: &TerminalSession) {
        for instance in self.sockets.instances.keys() {
            terminal.remove_webview(instance);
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
            self.sockets.unmount(mount);
        }
        self.drain_placements(terminal);
    }

    fn disconnect_socket(&mut self, terminal: &TerminalSession, owner: u64) {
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

    fn web_event(&mut self, terminal: &TerminalSession, event: WebviewEvent<()>) -> bool {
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
            } => {
                self.sockets
                    .mount(terminal, instance.to_string(), mount, spec);
                // An update can be queued ahead of the host's Mounted event.
                // Publish the current input gate even if the first placement
                // signaled a different value for this same mount.
                if let Some(m) = self.sockets.mounts.get(&mount)
                    && let Some(socket) = self.listener.socket_host()
                    && let Err(error) = socket.set_interactive(&m.instance, m.interactive)
                {
                    tracing::warn!("initialize Orzma input: {error:#}");
                }
            }
            WebviewEvent::Resized { mount, size } => {
                if let Some(m) = self.sockets.mounts.get_mut(&mount) {
                    m.spec = MountSpec::new(m.spec.handle().clone(), m.spec.url(), size)
                        .with_bridge(m.spec.bridged())
                        .with_interactive(m.spec.interactive())
                        .with_preload(m.spec.preload().to_vec())
                        .with_forward_keys(m.keys.clone());
                }
            }
            WebviewEvent::Unmounted { mounts } => {
                for key in mounts {
                    self.sockets.unmount(key);
                }
            }
            WebviewEvent::FocusChanged { focused } => {
                self.focus_changed(focused);
                return false;
            }
            WebviewEvent::ForwardKeysChanged { handle, keys } => {
                self.sockets.forward_keys(handle.as_str(), &keys)
            }
            WebviewEvent::PageReply {
                mount,
                page_req,
                outcome,
            } => {
                self.sockets.page_reply(mount, &page_req, outcome);
                return false;
            }
            WebviewEvent::PageEvent {
                mount,
                event,
                payload,
            } => {
                self.sockets.page_event(mount, &event, &payload);
                return false;
            }
            WebviewEvent::Navigate { mount, navigation } => {
                return self.sockets.navigate(mount, navigation);
            }
        }
        true
    }
}
