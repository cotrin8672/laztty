use super::{
    CellSize, ORZMA_TOKEN_ENV, PlacementReady, ServerEvent, SurfaceAnchoring, SurfaceMountLayout,
    ext::Action, server::Emit, socket::SocketClient,
};
use anyhow::{Context, Result, anyhow};
use crossbeam_channel::{Receiver, bounded, unbounded};
use orzma_vt::prelude::{InstanceId, PlacementSize};
use orzma_webview_host::{
    control_socket::{ConnectionId, ControlEvent, ControlSocket},
    error::{Refusal, WebviewHostError},
    host::{HostOutput, MuxRequest, PlacementSignal, WebviewHost},
};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

pub use orzma_webview_host::boundary::{
    ForwardChord, MountId, MountSpec, Navigation, PageOutcome, WebviewAsset, WebviewCommand,
    WebviewEvent,
};

#[derive(Clone)]
pub struct SocketHost {
    state: Arc<Mutex<State>>,
    emit: Emit,
    closed: watch::Sender<bool>,
}

struct State {
    webviews: WebviewHost<()>,
    writers: HashMap<u64, (Receiver<String>, SocketClient)>,
    focused: Option<MountId>,
    handles: HashMap<String, u64>,
    mounted: HashMap<MountId, Mount>,
    calls: HashMap<(MountId, String), PendingCall>,
}

struct Mount {
    owner: u64,
    instance: String,
    interactive: bool,
    focusable: bool,
}

struct PendingCall {
    owner: u64,
    req_id: String,
}

impl SocketHost {
    pub(super) fn new(path: &Path, emit: Emit) -> Result<(Self, String)> {
        // Supply the path to Orzma's state machine. Laztty owns the listener's
        // lifetime so stopping a pane also closes its accepted sockets.
        let (socket, _) = ControlSocket::injected(path);
        let mut webviews = WebviewHost::with_socket(socket);
        let token = webviews
            .bind_pane(())?
            .into_iter()
            .find_map(|(name, value)| (name == ORZMA_TOKEN_ENV).then_some(value))
            .context("Orzma host did not issue a pane token")?;
        let state = Arc::new(Mutex::new(State {
            webviews,
            writers: HashMap::new(),
            focused: None,
            handles: HashMap::new(),
            mounted: HashMap::new(),
            calls: HashMap::new(),
        }));
        let (closed, _) = watch::channel(false);
        Ok((
            Self {
                state,
                emit,
                closed,
            },
            token,
        ))
    }

    fn with_state<T>(&self, action: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("Orzma state lock poisoned"))?;
        let result = action(&mut state);
        for (lines, client) in state.writers.values() {
            for line in lines.try_iter() {
                client.push(line.into_bytes());
            }
        }
        result
    }

    pub(super) fn hello(&self, owner: u64, token: String, client: SocketClient) -> Result<bool> {
        self.with_state(|state| {
            let (writer, lines) = unbounded();
            let (reply, accepted) = bounded(1);
            let _ = state.webviews.control(ControlEvent::Hello {
                connection: ConnectionId::new(owner),
                token,
                writer,
                reply,
            })?;
            let accepted = accepted.try_recv()?;
            if accepted {
                state.writers.insert(owner, (lines, client));
            }
            Ok(accepted)
        })
    }

    pub(super) fn control(&self, event: ControlEvent) -> Result<HostOutput<()>> {
        self.with_state(|state| Ok(state.webviews.control(event)?))
    }

    pub(super) fn dispatch_control(&self, event: ControlEvent, owner: u64) -> Result<()> {
        let released = match &event {
            ControlEvent::Unregister { handle, .. } => Some(handle.to_string()),
            _ => None,
        };
        self.with_state(|state| {
            if let ControlEvent::Focus {
                instance: Some(instance),
                ..
            } = &event
                && state
                    .mounted
                    .values()
                    .any(|m| m.instance == *instance && (!m.interactive || !m.focusable))
            {
                return Ok(());
            }
            let output = state.webviews.control(event)?;
            self.deliver(state, output, released.is_none().then_some(owner));
            if let Some(handle) = released {
                state.handles.remove(&handle);
                (self.emit)(ServerEvent::Unregister { owner, handle });
            }
            Ok(())
        })
    }

    pub(super) fn close_signal(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    /// The upstream socket mount checks ownership and size and returns a
    /// single placement request without committing any terminal state.
    pub(super) fn placement_request(
        &self,
        owner: u64,
        instance: &str,
        action: Action,
        ready: PlacementReady,
    ) -> Result<()> {
        self.with_state(|state| {
            if !self.pane_open() {
                return Ok(());
            }
            let event = match action {
                Action::Mount(size, layout) => {
                    let (row, col) = match layout.anchoring {
                        SurfaceAnchoring::At { row, col } => (row, col),
                        _ => (0, 0),
                    };
                    let request = ControlEvent::Mount {
                        connection: ConnectionId::new(owner),
                        instance: instance.to_owned(),
                        row,
                        col,
                        rows: size.rows,
                        cols: size.cols,
                    };
                    match state.webviews.control(request) {
                        Ok(output) => {
                            let (_, mut requests) = output.into_parts();
                            let Some(MuxRequest::MountPlacement { instance, .. }) = requests.pop()
                            else {
                                anyhow::bail!("missing Orzma placement");
                            };
                            ServerEvent::Mount {
                                owner,
                                instance: instance.to_string(),
                                size,
                                layout,
                                ready: Some(ready),
                            }
                        }
                        Err(error) => {
                            let code = match error {
                                WebviewHostError::Refused(Refusal::UnknownInstance) => {
                                    "unknown_instance"
                                }
                                WebviewHostError::Refused(Refusal::MalformedInstance) => {
                                    "malformed_instance"
                                }
                                WebviewHostError::Refused(Refusal::SizeOutOfRange) => {
                                    "size_out_of_range"
                                }
                                _ => error.wire_code(),
                            };
                            if let Some(accepted) = ready.accept() {
                                accepted.complete(Err(code.into()));
                            }
                            return Ok(());
                        }
                    }
                }
                Action::Update(update) => ServerEvent::Update {
                    owner,
                    instance: instance.to_owned(),
                    update,
                    ready,
                },
            };
            (self.emit)(event);
            Ok(())
        })
    }

    pub(super) fn registration_ready(
        &self,
        output: HostOutput<()>,
        handle: String,
        owner: u64,
    ) -> Result<bool> {
        self.with_state(|state| {
            if !self.pane_open() {
                return Ok(false);
            }
            state.handles.insert(handle, owner);
            self.deliver(state, output, None);
            Ok(true)
        })
    }

    pub(super) fn pane_open(&self) -> bool {
        !*self.closed.borrow()
    }

    pub(super) async fn wait_for_pane_close(&self) {
        let _ = self.closed.subscribe().wait_for(|closed| *closed).await;
    }

    pub(super) fn pane_closed(&self) -> Result<()> {
        self.with_state(|state| {
            let output = state.webviews.pane_closed(());
            self.closed.send_replace(true);
            self.deliver(state, output, None);
            Ok(())
        })
    }

    pub(super) fn disconnected(&self, owner: u64) {
        let _ = self.with_state(|state| {
            state.writers.remove(&owner);
            state.handles.retain(|_, id| *id != owner);
            let output = state.webviews.control(ControlEvent::Disconnect {
                connection: ConnectionId::new(owner),
            })?;
            self.deliver(state, output, None);
            Ok(())
        });
    }

    // Queue events before releasing the state lock so a concurrent VT or
    // socket transition cannot deliver an unmount before its mount.
    fn deliver(&self, state: &mut State, output: HostOutput<()>, owner: Option<u64>) {
        let (events, requests) = output.into_parts();
        for event in events {
            match &event {
                WebviewEvent::FocusChanged { focused } => state.focused = *focused,
                WebviewEvent::Mounted {
                    mount,
                    instance,
                    spec,
                    ..
                } => {
                    if let Some(owner) = state.handles.get(spec.handle().as_str()) {
                        state.mounted.insert(
                            *mount,
                            Mount {
                                instance: instance.to_string(),
                                owner: *owner,
                                interactive: spec.interactive(),
                                focusable: false,
                            },
                        );
                    }
                }
                WebviewEvent::Unmounted { mounts } => {
                    for mount in mounts {
                        state.mounted.remove(mount);
                    }
                    state.calls.retain(|(mount, _), _| !mounts.contains(mount));
                }
                WebviewEvent::PageReply {
                    mount, page_req, ..
                } => {
                    state.calls.remove(&(*mount, page_req.clone()));
                }
                _ => (),
            }
            (self.emit)(ServerEvent::Webview(event));
        }
        for request in requests {
            match request {
                MuxRequest::MountPlacement {
                    instance,
                    row,
                    column,
                    size,
                    ..
                } => {
                    if let Some(owner) = owner {
                        (self.emit)(ServerEvent::Mount {
                            owner,
                            instance: instance.to_string(),
                            size: CellSize {
                                rows: size.rows,
                                cols: size.cols,
                            },
                            layout: SurfaceMountLayout::at(row.0, column.0),
                            ready: None,
                        });
                    }
                }
                MuxRequest::RemovePlacements { instances, .. } => {
                    if let Some(owner) = owner {
                        for instance in instances {
                            (self.emit)(ServerEvent::Unmount {
                                owner,
                                instance: instance.to_string(),
                            });
                        }
                    } else {
                        (self.emit)(ServerEvent::RemovePlacements {
                            instances: instances
                                .into_iter()
                                .map(|instance| instance.to_string())
                                .collect(),
                        });
                    }
                }
                MuxRequest::SelectPane { .. } => (self.emit)(ServerEvent::SelectPane),
            }
        }
    }

    pub fn command(&self, command: WebviewCommand) -> Result<()> {
        self.with_state(|state| {
            if let WebviewCommand::Focus { mount: Some(mount) } = &command
                && state.mounted.get(mount).is_some_and(|m| !m.interactive)
            {
                return Ok(());
            }
            if let WebviewCommand::PageCall {
                mount, page_req, ..
            } = &command
                && let Some(mounted) = state.mounted.get(mount)
            {
                let owner = mounted.owner;
                if state.calls.len() >= 128
                    || state
                        .calls
                        .values()
                        .filter(|call| call.owner == owner)
                        .count()
                        >= 64
                    || state.calls.keys().filter(|(id, _)| id == mount).count() >= 32
                    || state.calls.contains_key(&(*mount, page_req.clone()))
                {
                    (self.emit)(ServerEvent::Webview(WebviewEvent::PageReply {
                        mount: *mount,
                        page_req: page_req.clone(),
                        outcome: Err("overloaded".into()),
                    }));
                    return Ok(());
                }

                let key = (*mount, page_req.clone());
                let output = state.webviews.command(command)?;
                // The state lock serializes commands and with_state drains the
                // writer on every exit. Only this call's push can be present.
                if let Some((lines, client)) = state.writers.get(&owner)
                    && let Ok(line) = lines.try_recv()
                {
                    #[derive(serde::Deserialize)]
                    struct Call {
                        #[serde(rename = "reqId")]
                        req_id: String,
                    }
                    let Call { req_id } = serde_json::from_str(&line)?;
                    state.calls.insert(key, PendingCall { owner, req_id });
                    client.push(line.into_bytes());
                }
                self.deliver(state, output, None);
                return Ok(());
            }
            let output = state.webviews.command(command)?;
            self.deliver(state, output, None);
            Ok(())
        })
    }

    /// Settle only this relay in upstream InFlightCalls. Its real, late reply
    /// will be ignored by the upstream owner + request-ID lookup.
    pub fn expire_call(&self, mount: MountId, page_req: &str) -> Result<()> {
        self.with_state(|state| {
            if let Some(call) = state.calls.get(&(mount, page_req.into())) {
                let output = state.webviews.control(ControlEvent::Reply {
                    connection: ConnectionId::new(call.owner),
                    req_id: call.req_id.clone(),
                    ok: false,
                    value: serde_json::Value::Null,
                    error: Some("timeout".into()),
                })?;
                self.deliver(state, output, None);
            }
            Ok(())
        })
    }

    /// Compare a queued focus notification against the pane's current host state.
    pub fn focus_matches(&self, focused: Option<MountId>) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.focused == focused)
    }

    pub fn placement_mounted(&self, instance: &str, rows: u16, cols: u16) -> Result<()> {
        self.placement_mounted_with(instance, rows, cols, true)?;
        self.set_focusable(instance, true)
    }

    pub fn placement_mounted_with(
        &self,
        instance: &str,
        rows: u16,
        cols: u16,
        interactive: bool,
    ) -> Result<()> {
        let signal = PlacementSignal::Mounted {
            instance: parse_instance(instance)?,
            size: PlacementSize { rows, cols },
        };
        self.with_state(|state| {
            let output = state.webviews.placement_signal((), signal);
            self.deliver(state, output, None);
            self.apply_input(state, instance, interactive)
        })
    }

    /// The selected attachment can accept CLI focus only when the target
    /// has been projected and is ready there. Never swallow focus releases.
    pub fn set_focusable(&self, instance: &str, focusable: bool) -> Result<()> {
        self.with_state(|state| {
            if let Some(mounted) = state.mounted.values_mut().find(|m| m.instance == instance) {
                mounted.focusable = focusable;
            }
            Ok(())
        })
    }

    pub fn set_interactive(&self, instance: &str, interactive: bool) -> Result<()> {
        self.with_state(|state| self.apply_input(state, instance, interactive))
    }

    fn apply_input(&self, state: &mut State, instance: &str, interactive: bool) -> Result<()> {
        if let Some((id, mounted)) = state
            .mounted
            .iter_mut()
            .find(|(_, m)| m.instance == instance)
        {
            mounted.interactive = interactive;
            if !interactive && state.focused == Some(*id) {
                let output = state
                    .webviews
                    .command(WebviewCommand::Focus { mount: None })?;
                self.deliver(state, output, None);
            }
        }
        Ok(())
    }

    pub fn placement_unmounted(&self, instance: Option<&str>) -> Result<()> {
        self.placement(PlacementSignal::Unmounted {
            instance: instance.map(parse_instance).transpose()?,
        })
    }

    pub fn placements_evicted(&self, instances: &[String]) -> Result<()> {
        let instances = instances
            .iter()
            .map(|instance| parse_instance(instance))
            .collect::<Result<_, _>>()?;
        self.placement(PlacementSignal::Evicted { instances })
    }

    fn placement(&self, signal: PlacementSignal) -> Result<()> {
        self.with_state(|state| {
            let output = state.webviews.placement_signal((), signal);
            self.deliver(state, output, None);
            Ok(())
        })
    }

    pub fn set_active(&self, active: bool) -> Result<()> {
        self.with_state(|state| {
            let output = state.webviews.active_pane_changed(active.then_some(()));
            self.deliver(state, output, None);
            Ok(())
        })
    }

    pub fn set_visible(&self, visible: bool) -> Result<()> {
        self.with_state(|state| {
            state.webviews.visible_panes_changed(visible.then_some(()));
            Ok(())
        })
    }
}

fn parse_instance(instance: &str) -> Result<InstanceId> {
    instance
        .parse()
        .map_err(|_| anyhow!("invalid WebView instance ID"))
}
