use super::{CellRect, ORZMA_TOKEN_ENV, ServerEvent, server::Emit, socket::SocketClient};
use anyhow::{Context, Result, anyhow};
use crossbeam_channel::{Receiver, bounded, unbounded};
use orzma_vt::prelude::{InstanceId, PlacementSize};
use orzma_webview_host::{
    control_socket::{ConnectionId, ControlEvent, ControlSocket},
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
            let output = state.webviews.control(event)?;
            self.deliver(state, output, released.is_none().then_some(owner));
            if let Some(handle) = released {
                (self.emit)(ServerEvent::Unregister { owner, handle });
            }
            Ok(())
        })
    }

    pub(super) fn registration_ready(&self, output: HostOutput<()>) -> Result<bool> {
        self.with_state(|state| {
            if !self.pane_open() {
                return Ok(false);
            }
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
            if let WebviewEvent::FocusChanged { focused } = &event {
                state.focused = *focused;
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
                            rect: CellRect {
                                row: row.0,
                                col: column.0,
                                rows: size.rows,
                                cols: size.cols,
                            },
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
            let output = state.webviews.command(command)?;
            self.deliver(state, output, None);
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
        self.placement(PlacementSignal::Mounted {
            instance: parse_instance(instance)?,
            size: PlacementSize { rows, cols },
        })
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
