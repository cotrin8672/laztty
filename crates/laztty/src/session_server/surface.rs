//! The pane owns registrations and terminal placements. Each subscribed
//! attachment hosts its own pages and receives only its own RPC results.
mod apc;
mod assets;
mod keys;
mod pages;
mod placement;
mod socket;
#[cfg(test)]
mod tests;

use super::{SessionMux, Wake, clipboard, view::View};
use crate::session_wire::{PageRequest, Surface};
use anyhow::{Context, Result, ensure};
use laztty_core::{Frame, FrameHistory, TerminalSession};
use laztty_session::{PaneId, PanePlacement};

use laztty_surface::{ServerEvent, SurfaceServer};
use pages::Connection;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

#[derive(Default)]
pub(super) struct Surfaces {
    panes: BTreeMap<PaneId, Pane>,
    apc: BTreeMap<u64, apc::View>,
    // Only v1 socket pages require SSH guest consent. APC is always offline.
    legacy: BTreeSet<u64>,
    subscribers: BTreeMap<u64, Arc<Connection>>,
    // WindowFocus can precede an SSH guest's opt-in.
    epochs: BTreeMap<u64, u64>,
    foreground: Vec<u64>,
}

/// Bind only after a successful mux insertion, including a recovery worker's
/// handoff. Until then, early requests wait on this exact terminal's queue.
pub(super) struct Source {
    pub clipboard: clipboard::Source,
    pane: Option<Pane>,
}

impl Source {
    pub fn new(clipboard: clipboard::Source, wake: &Wake, env: &mut Vec<(String, String)>) -> Self {
        let pane = Pane::listen(wake.clone())
            .map_err(|error| tracing::warn!("pane surface IPC unavailable: {error:#}"))
            .ok();
        if let Some(pane) = &pane {
            env.extend(pane.listener.child_env());
        }
        Self { clipboard, pane }
    }
    pub fn bind(self, id: PaneId, surfaces: &mut Surfaces) {
        self.clipboard.bind(id);
        if let Some(pane) = self.pane {
            pane.wake.ready();
            surfaces.panes.insert(id, pane);
        }
    }
}

struct Pane {
    wake: Wake,
    listener: SurfaceServer,
    events: mpsc::Receiver<ServerEvent>,
    overflow: Arc<AtomicBool>,
    state: Option<(bool, bool)>,
    sockets: socket::Sockets,
}

impl Surfaces {
    pub fn remove(&mut self, id: PaneId) {
        self.panes.remove(&id);
        for view in self.apc.values_mut() {
            view.remove_pane(id);
        }
    }

    pub fn subscribe(&mut self, id: u64, push: super::window::PushSink, legacy: bool) {
        self.apc.entry(id).or_default();
        if legacy {
            self.legacy.insert(id);
        }
        self.subscribers
            .entry(id)
            .or_insert_with(|| Arc::new(Connection::new(push)));
    }

    pub fn release_focus(&mut self, view: u64, pane: PaneId) {
        if let Some(pane) = self.panes.get_mut(&pane) {
            pane.release_focus(view);
        }
    }

    pub fn detach(&mut self, id: u64) {
        self.epochs.remove(&id);
        self.foreground.retain(|&view| view != id);
        self.subscribers.remove(&id);
        self.legacy.remove(&id);
        self.apc.remove(&id);
        for pane in self.panes.values_mut() {
            pane.detach(id);
        }
    }

    pub fn focus(&mut self, id: u64, focused: bool, epoch: u64) -> bool {
        if self.epochs.get(&id).is_some_and(|&seen| epoch <= seen) {
            return false;
        }
        self.epochs.insert(id, epoch);
        self.foreground.retain(|&view| view != id);
        if focused {
            self.foreground.push(id);
        }
        true
    }

    fn target(&self) -> Option<u64> {
        self.foreground
            .iter()
            .rev()
            .find(|id| self.legacy.contains(id))
            .copied()
    }

    pub fn legacy_offer(&self, view: u64, panes: &[(PanePlacement, Frame, FrameHistory)]) -> bool {
        self.subscribers.contains_key(&view)
            && !self.legacy.contains(&view)
            && panes.iter().any(|(placement, frame, _)| {
                self.panes
                    .get(&placement.id)
                    .is_some_and(|pane| frame.webviews.iter().any(|p| pane.sockets.mounted(&p.id)))
            })
    }

    // Metadata lives for the whole mount. Only Frame.webviews determines
    // whether an attachment should actually project it in this snapshot.
    pub fn snapshot(
        &mut self,
        view: u64,
        panes: &mut [(PanePlacement, Frame, FrameHistory)],
        cell: (u32, u32),
        mux: Option<&SessionMux>,
    ) -> Vec<Surface> {
        if !self.subscribers.contains_key(&view) {
            for (_, frame, _) in panes {
                frame.webviews.clear();
            }
            return Vec::new();
        }
        let mut output = Vec::new();
        let legacy = self.legacy.contains(&view);
        let mut apc = self.apc.get_mut(&view);
        if let Some(apc) = &mut apc
            && let Some(mux) = mux
        {
            apc.begin_snapshot(|pane, instance| {
                mux.terminal(pane)
                    .and_then(|terminal| terminal.apc_document(instance))
                    .is_some()
            });
        }
        for (placement, frame, _) in panes.iter_mut() {
            let terminal = mux.and_then(|mux| mux.terminal(placement.id));
            frame.webviews.retain(|p| {
                if let Some(apc) = &mut apc
                    && let Some(document) =
                        terminal.and_then(|terminal| terminal.apc_document(&p.id))
                    && apc.project(placement.id, p, &document, &mut output)
                {
                    return true;
                }
                legacy
                    && self
                        .panes
                        .get(&placement.id)
                        .is_some_and(|state| state.sockets.mounted(&p.id))
            });
        }
        if legacy {
            for (&id, state) in &mut self.panes {
                let frame = panes.iter().find(|(p, _, _)| p.id == id).map(|(_, f, _)| f);
                if let Some(socket) = state.listener.socket_host() {
                    state
                        .sockets
                        .snapshot(view, id, frame, cell, socket, &mut output);
                }
            }
        }
        output
    }

    pub fn request(&mut self, view: u64, request: PageRequest, mux: &SessionMux) -> Result<()> {
        let subscriber = self
            .subscribers
            .get(&view)
            .context("WebView delivery disabled")?;
        if let Some(apc) = self.apc.get_mut(&view)
            && apc.request(subscriber, &request, |pane, instance| {
                mux.terminal(pane)
                    .and_then(|terminal| terminal.apc_document(instance))
            })
        {
            return Ok(());
        }
        ensure!(self.legacy.contains(&view), "WebView delivery disabled");
        let foreground = self.target() == Some(view);
        let Some(pane) = self.panes.get_mut(&request.pane) else {
            return Ok(());
        };
        if let Some(terminal) = mux.terminal(request.pane).filter(|t| !t.exited()) {
            pane.request(terminal, view, subscriber, foreground, request)?;
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        mux: &SessionMux,
        views: &BTreeMap<u64, View>,
        dirty: &mut Vec<PaneId>,
    ) -> Vec<(u64, PaneId)> {
        let mut select = Vec::new();
        let target = self.target();
        self.panes.retain(|&pane, state| {
            let Some(terminal) = mux.terminal(pane).filter(|t| !t.exited()) else {
                return false;
            };
            if state.overflow.load(Ordering::Acquire) {
                tracing::warn!("closing saturated surface IPC for pane {pane}");
                state.clear_registrations(terminal);
                dirty.push(pane);
                return false;
            }
            let focused = target.filter(|id| {
                views
                    .get(id)
                    .is_some_and(|view| mux.visible_rect_in(view.location.tab, pane).is_some())
            });
            let active = focused.is_some_and(|id| views[&id].location.pane == pane);
            state.socket_state(focused, active);
            if state.poll(terminal, &mut select, pane) {
                dirty.push(pane);
            }
            true
        });
        select
    }
}

impl Pane {
    fn listen(wake: Wake) -> Result<Self> {
        let (send, events) = mpsc::sync_channel(256);
        let overflow = Arc::new(AtomicBool::new(false));
        let full = overflow.clone();
        let notify = wake.clone();
        let listener = SurfaceServer::start(move |event| {
            if send.try_send(event).is_err() {
                full.store(true, Ordering::Release);
            }
            notify.ready();
        })?;
        ensure!(listener.socket_host().is_some(), "Orzma socket unavailable");
        Ok(Self {
            wake,
            listener,
            events,
            overflow,
            state: None,
            sockets: Default::default(),
        })
    }

    fn poll(
        &mut self,
        terminal: &TerminalSession,
        select: &mut Vec<(u64, PaneId)>,
        pane: PaneId,
    ) -> bool {
        let mut changed = false;
        if self.sockets.has_registrations() {
            self.drain_placements(terminal);
        }
        for index in 0..128 {
            let Ok(event) = self.events.try_recv() else {
                break;
            };
            if index == 127 {
                self.wake.ready();
            }
            match event {
                ServerEvent::SelectPane => {
                    if let Some(view) = self.sockets.focused_view {
                        select.push((view, pane));
                    }
                }
                event => changed |= self.socket_event(terminal, event),
            }
        }
        changed
    }
}
