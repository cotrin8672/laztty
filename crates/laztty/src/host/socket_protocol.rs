use super::{Host, webview::WebViewTarget};
use crate::webview::{AssetSource, NativePageEvent, WebView};
use anyhow::Result;
use laztty_core::{Key, Modifiers, WebviewChange};
use laztty_session::PaneId;
use laztty_surface::{
    CellSize, ForwardChord, MountId, MountSpec, Navigation, PageOutcome, SocketHost, WebviewAsset,
    WebviewCommand, WebviewEvent,
};
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
};

const MAX_PENDING_PAGE_ACTIONS: usize = 32;
const MAX_PENDING_PAGE_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct SocketMount {
    pub(super) id: MountId,
    pub(super) spec: MountSpec,
    size: CellSize,
    projected: bool,
    pending: VecDeque<(usize, PageAction)>,
    pending_bytes: usize,
}

impl SocketMount {
    pub(super) fn viewport_size(&self, (width, height): (u32, u32)) -> (u32, u32) {
        (
            width.saturating_mul(u32::from(self.size.cols)),
            height.saturating_mul(u32::from(self.size.rows)),
        )
    }
}

enum PageAction {
    Reply {
        request: String,
        outcome: PageOutcome,
    },
    Event {
        event: String,
        payload: Value,
    },
    Navigate(Navigation),
}

impl PageAction {
    fn ready(&self, view: &WebView) -> bool {
        match self {
            Self::Event { .. } => view.page_ready(),
            Self::Reply { .. } | Self::Navigate(_) => view.controller_ready(),
        }
    }

    fn pending_bytes(&self) -> usize {
        let json_len =
            |value: &Value| serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len());
        match self {
            Self::Reply { request, outcome } => request.len().saturating_add(match outcome {
                Ok(value) => json_len(value),
                Err(error) => error.len(),
            }),
            Self::Event { event, payload } => event.len().saturating_add(json_len(payload)),
            Self::Navigate(Navigation::To(url)) => url.len(),
            Self::Navigate(_) => 0,
        }
    }

    fn apply(self, view: &mut WebView) {
        let result = match self {
            Self::Reply { request, outcome } => view.send_page_reply(&request, &outcome),
            Self::Event { event, payload } => view.send_page_event(&event, &payload),
            Self::Navigate(navigation) => view.navigate(&navigation),
        };
        if let Err(error) = result {
            tracing::warn!("apply WebView2 page command: {error:#}");
        }
    }
}

impl Host {
    fn socket_host(&self, pane: PaneId) -> Option<&SocketHost> {
        self.form_listeners.get(&pane)?.socket_host()
    }

    fn socket_command(&self, pane: PaneId, command: WebviewCommand) {
        if let Some(socket) = self.socket_host(pane)
            && let Err(error) = socket.command(command)
        {
            tracing::warn!("send WebView2 event: {error:#}");
        }
    }

    pub(super) fn drain_socket_placements(&self) {
        for (&pane, forms) in &self.form_listeners {
            let (Some(session), Some(socket)) = (self.session.session(pane), forms.socket_host())
            else {
                continue;
            };
            for change in session.take_webview_changes() {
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
                    tracing::warn!("synchronize WebView2 placement: {error:#}");
                }
            }
        }
    }

    pub(super) fn update_socket_panes(&mut self) {
        let active = self.session.active_id();
        let minimized = self.window.is_minimized() == Some(true);
        for (&pane, forms) in &mut self.form_listeners {
            let visible = !minimized && self.session.visible_rect(pane).is_some();
            forms.update_socket_state(pane == active, visible);
        }
    }

    pub(super) fn socket_webview_event(&mut self, pane: PaneId, event: WebviewEvent<()>) {
        match event {
            WebviewEvent::AssetRegistered { handle, asset } => {
                if let WebviewAsset::Inline(html) = asset
                    && let Some(registration) =
                        self.webviews.socket.registrations.get_mut(handle.as_str())
                    && registration.pane == pane
                {
                    registration.asset = Some(Arc::new(AssetSource::Inline(Arc::new(html))));
                }
            }
            WebviewEvent::AssetReleased { handle } => {
                if let Some(registration) =
                    self.webviews.socket.registrations.get_mut(handle.as_str())
                    && registration.pane == pane
                {
                    registration.asset = None;
                }
            }
            WebviewEvent::Mounted {
                mount,
                instance,
                spec,
                ..
            } => {
                self.begin_socket_mount(pane, instance.to_string(), mount, spec);
            }
            WebviewEvent::Resized { mount, size } => {
                self.resize_socket_mount(
                    pane,
                    mount,
                    CellSize {
                        rows: size.rows,
                        cols: size.cols,
                    },
                );
            }
            WebviewEvent::Unmounted { mounts } => {
                for mount in mounts {
                    self.end_socket_mount(pane, mount);
                }
            }
            WebviewEvent::FocusChanged { focused } => self.socket_focus_changed(pane, focused),
            WebviewEvent::ForwardKeysChanged { handle, keys } => {
                for web in
                    self.webviews.socket.instances.values_mut().filter(|web| {
                        web.handle.as_ref() == handle.as_str() && web.pane.owner == pane
                    })
                {
                    if let Some(mount) = &mut web.mount {
                        mount.spec = mount.spec.clone().with_forward_keys(keys.clone());
                    }
                    if let Some(view) = &web.pane.view {
                        view.set_forward_keys(&keys);
                    }
                }
            }
            WebviewEvent::PageReply {
                mount,
                page_req,
                outcome,
            } => {
                self.deliver_page_action(
                    pane,
                    mount,
                    PageAction::Reply {
                        request: page_req,
                        outcome,
                    },
                );
            }
            WebviewEvent::PageEvent {
                mount,
                event,
                payload,
            } => {
                self.deliver_page_action(pane, mount, PageAction::Event { event, payload });
            }
            WebviewEvent::Navigate { mount, navigation } => {
                self.deliver_page_action(pane, mount, PageAction::Navigate(navigation));
            }
        }
    }

    fn begin_socket_mount(
        &mut self,
        pane: PaneId,
        instance: String,
        mount: MountId,
        spec: MountSpec,
    ) {
        let Some((id, web)) = self
            .webviews
            .socket
            .instances
            .get_key_value(instance.as_str())
        else {
            return;
        };
        if web.pane.owner != pane || web.handle.as_ref() != spec.handle().as_str() {
            return;
        }
        let id = id.clone();
        if let Some(prior) = &web.mount {
            if prior.id == mount {
                return;
            }
            self.end_socket_mount(pane, prior.id);
        }
        let web = self.webviews.socket.instances.get_mut(&id).unwrap();
        web.pane.interactive = spec.interactive();
        let size = spec.size();
        web.mount = Some(SocketMount {
            id: mount,
            spec,
            size: CellSize {
                rows: size.rows,
                cols: size.cols,
            },
            projected: false,
            pending: VecDeque::new(),
            pending_bytes: 0,
        });
        self.webviews.socket.mounts.insert((pane, mount), id);
        self.invalidate();
    }

    fn resize_socket_mount(&mut self, pane: PaneId, mount: MountId, size: CellSize) {
        let Some(id) = self.webviews.socket.mounts.get(&(pane, mount)).cloned() else {
            return;
        };
        let Some(web) = self.webviews.socket.instances.get_mut(&id) else {
            return;
        };
        let Some(mount) = &mut web.mount else {
            return;
        };
        mount.size = size;
        if let Some(view) = &mut web.pane.view
            && let Err(error) = view.resize_hidden(mount.viewport_size(self.renderer.cell_size()))
        {
            self.socket_webview_failed(&id, error);
        }
        self.invalidate();
    }

    pub(super) fn end_socket_mount(&mut self, pane: PaneId, mount: MountId) {
        let Some(id) = self.webviews.socket.mounts.remove(&(pane, mount)) else {
            return;
        };
        if self.webviews.socket.requested_focus == Some((pane, mount)) {
            self.webviews.socket.requested_focus = None;
        }
        self.forget_webview(&WebViewTarget::Socket(id.clone()));
        if let Some(web) = self.webviews.socket.instances.get_mut(&id) {
            web.mount = None;
            web.pane.view = None;
        }
        self.invalidate();
    }

    fn socket_focus_matches(&self, pane: PaneId, mount: Option<MountId>) -> bool {
        self.socket_host(pane)
            .is_some_and(|socket| socket.focus_matches(mount))
    }

    fn socket_focus_changed(&mut self, pane: PaneId, mount: Option<MountId>) {
        if !self.socket_focus_matches(pane, mount) {
            return;
        }
        if let Some(mount) = mount {
            if self.webviews.socket.mounts.contains_key(&(pane, mount)) {
                self.webviews.socket.requested_focus = Some((pane, mount));
                self.apply_socket_focus();
            }
        } else {
            if self
                .webviews
                .socket
                .requested_focus
                .is_some_and(|(owner, _)| owner == pane)
            {
                self.webviews.socket.requested_focus = None;
            }
            if let Some(WebViewTarget::Socket(id)) = self.webviews.focus()
                && self
                    .webviews
                    .socket
                    .instances
                    .get(id)
                    .is_some_and(|web| web.pane.owner == pane)
            {
                self.restore_terminal_focus_native();
            }
        }
    }

    pub(super) fn select_socket_pane(&mut self, pane: PaneId) {
        let Some(focus) = self
            .webviews
            .socket
            .requested_focus
            .filter(|&(owner, mount)| {
                owner == pane && self.socket_focus_matches(pane, Some(mount))
            })
        else {
            return;
        };
        // The placement host sends FocusChanged first, then SelectPane.
        // Preserve that request while the pane switch releases old focus.
        self.webviews.socket.requested_focus = None;
        if let Err(error) = self.activate_pane(pane) {
            tracing::warn!("select the WebView2 pane: {error:#}");
        } else {
            self.webviews.socket.requested_focus = Some(focus);
            self.apply_socket_focus();
        }
    }

    pub(super) fn apply_socket_focus(&mut self) {
        let Some((pane, mount)) = self.webviews.socket.requested_focus else {
            return;
        };
        if self.session.active_id() != pane || self.renderer.composition_pending() {
            return;
        }
        if !self.socket_focus_matches(pane, Some(mount)) {
            self.webviews.socket.requested_focus = None;
            return;
        }
        let Some(id) = self.webviews.socket.mounts.get(&(pane, mount)).cloned() else {
            self.webviews.socket.requested_focus = None;
            return;
        };
        let target = WebViewTarget::Socket(id.clone());
        if self
            .webview_for(&target)
            .and_then(WebView::placement)
            .is_some()
        {
            self.webviews.socket.requested_focus = None;
            if let Err(error) = self.focus_webview_native(&target) {
                self.socket_webview_failed(&id, error);
            }
        }
    }

    pub(super) fn notify_socket_focus(&self, target: &WebViewTarget, focused: bool) {
        if let WebViewTarget::Socket(id) = target
            && let Some(web) = self.webviews.socket.instances.get(id)
            && let Some(mount) = &web.mount
            && self
                .webviews
                .socket
                .mounts
                .contains_key(&(web.pane.owner, mount.id))
        {
            self.socket_command(
                web.pane.owner,
                WebviewCommand::Focus {
                    mount: focused.then_some(mount.id),
                },
            );
        }
    }

    pub(super) fn update_socket_compositing(&mut self) {
        let panes: HashSet<_> = self
            .webviews
            .socket
            .mounts
            .iter()
            .filter_map(|(&(pane, _), instance)| {
                let mount = self
                    .webviews
                    .socket
                    .instances
                    .get(instance)?
                    .mount
                    .as_ref()?;
                (!mount.projected).then_some(pane)
            })
            .collect();
        for pane in panes {
            let Some(session) = self.session.session(pane) else {
                continue;
            };
            // Start the document when it first intersects its pane's own viewport.
            // A hidden tab gets a layout viewport without a window placement.
            for placement in session.webview_placements_with_overscan(self.scroll_pixels(pane) != 0)
            {
                if let Some(web) = self
                    .webviews
                    .socket
                    .instances
                    .get_mut(placement.id.as_str())
                    && web.pane.owner == pane
                    && let Some(mount) = &mut web.mount
                    && !mount.projected
                {
                    mount.projected = true;
                    mount.size = CellSize {
                        rows: placement.rows,
                        cols: placement.cols,
                    };
                    let bridged = mount.spec.bridged();
                    let mount = mount.id;
                    let id = self.webviews.socket.mounts[&(pane, mount)].clone();
                    if let Err(error) = self.start_socket_webview(&id) {
                        self.socket_webview_failed(&id, error);
                    } else if bridged {
                        self.socket_command(pane, WebviewCommand::Composited { mount });
                    }
                }
            }
        }
    }

    fn deliver_page_action(&mut self, pane: PaneId, mount: MountId, action: PageAction) {
        let Some(id) = self.webviews.socket.mounts.get(&(pane, mount)).cloned() else {
            return;
        };
        if let Err(error) = self.start_socket_webview(&id) {
            self.socket_webview_failed(&id, error);
            return;
        }
        self.poll_socket_page(&id);
        let Some(web) = self.webviews.socket.instances.get_mut(&id) else {
            return;
        };
        let (Some(current), Some(view)) = (&mut web.mount, &mut web.pane.view) else {
            return;
        };
        if action.ready(view) {
            action.apply(view);
        } else {
            let bytes = action.pending_bytes();
            if current.pending.len() < MAX_PENDING_PAGE_ACTIONS
                && current.pending_bytes.saturating_add(bytes) <= MAX_PENDING_PAGE_BYTES
            {
                current.pending.push_back((bytes, action));
                current.pending_bytes += bytes;
            } else {
                tracing::warn!("pending WebView2 page commands exceeded the queue limit");
            }
        }
    }

    pub(super) fn poll_socket_page(&mut self, id: &Rc<str>) {
        let Some(web) = self.webviews.socket.instances.get_mut(id) else {
            return;
        };
        let (Some(mount), Some(view)) = (&mut web.mount, &mut web.pane.view) else {
            return;
        };
        // A stalled document can still be navigated. Only page events wait for
        // the document, so navigation may pass events that are still pending.
        while let Some(index) = mount
            .pending
            .iter()
            .position(|(_, action)| action.ready(view))
            && let Some((bytes, action)) = mount.pending.remove(index)
        {
            mount.pending_bytes -= bytes;
            action.apply(view);
        }
        let pane = web.pane.owner;
        let mount = mount.id;
        let events = view.drain_protocol_events();
        for event in events {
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
                    if let Err(error) =
                        self.forward_socket_key(pane, id, &chord, scan, repeats, text)
                    {
                        tracing::warn!("forward WebView2 key to terminal: {error:#}");
                    }
                    continue;
                }
            };
            self.socket_command(pane, command);
        }
    }

    fn forward_socket_key(
        &self,
        pane: PaneId,
        id: &Rc<str>,
        chord: &ForwardChord,
        scan: u8,
        repeats: u16,
        translated: Option<char>,
    ) -> Result<()> {
        if !self.webview_accepts_keyboard(&WebViewTarget::Socket(id.clone())) {
            return Ok(());
        }
        let Some(session) = self.session.session(pane) else {
            return Ok(());
        };
        let mut mods = Modifiers::default();
        for modifier in chord.mods() {
            match modifier.as_str() {
                "alt" => mods.alt = true,
                "ctrl" => mods.ctrl = true,
                "shift" => mods.shift = true,
                // The terminal's key encoding has no Super modifier.
                "meta" => (),
                _ => return Ok(()),
            }
        }
        let name = chord.key();
        if let Some(key) = forwarded_named_key(name, mods, scan) {
            for _ in 0..repeats.max(1) {
                session.key(key, mods)?;
            }
        } else if let Some(character) = translated.or_else(|| match name.as_bytes() {
            [byte] if byte.is_ascii_graphic() => Some(char::from(if mods.shift {
                byte.to_ascii_uppercase()
            } else {
                *byte
            })),
            _ => None,
        }) {
            let mut text = String::with_capacity(usize::from(repeats.max(1)) * 2);
            for _ in 0..repeats.max(1) {
                if mods.alt {
                    text.push('\x1b');
                }
                text.push(character);
            }
            session.text(&text)?;
        }
        Ok(())
    }
}

fn forwarded_named_key(name: &str, mods: Modifiers, scan: u8) -> Option<Key> {
    Some(match name {
        "tab" | "backtab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        " " | "space" => Key::Space,
        "down" => Key::Down,
        "up" => Key::Up,
        "left" => Key::Left,
        "right" => Key::Right,
        "pagedown" => Key::PageDown,
        "pageup" => Key::PageUp,
        "home" => Key::Home,
        "end" => Key::End,
        "enter" => Key::Enter,
        "backspace" => Key::Backspace,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        _ if mods.ctrl && matches!(name.as_bytes(), [b'a'..=b'z']) => Key::ControlLetter {
            letter: name.as_bytes()[0].to_ascii_uppercase(),
            scan,
        },
        _ => {
            let number: u8 = name.strip_prefix('f')?.parse().ok()?;
            if !(1..=12).contains(&number) {
                return None;
            }
            Key::Function(number)
        }
    })
}
