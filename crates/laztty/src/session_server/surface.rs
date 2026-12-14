//! The pane owns the IPC endpoint and the document host, independently of views.
mod forms;
mod keys;
mod socket;
#[cfg(test)]
mod tests;

use super::{SessionMux, Wake, clipboard, view::View};
use crate::{
    session_wire::Surface,
    surface_host::{Frame, Host, HostCommand, HostEvent, Input},
};
use anyhow::{Context, Result, ensure};
use laztty_core::TerminalSession;
use laztty_session::PaneId;
use laztty_surface::{CellSize, ServerEvent, SurfaceServer};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

#[derive(Default)]
pub(super) struct Surfaces(BTreeMap<PaneId, Pane>);

pub(super) fn select_view(
    views: impl IntoIterator<Item = (u64, bool, bool)>,
    owner: Option<u64>,
) -> Option<u64> {
    let mut fallback = None;
    for (id, visible, focused) in views {
        if visible && focused {
            return Some(id);
        }
        if visible && Some(id) == owner {
            fallback = Some(id);
        }
    }
    fallback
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
            surfaces.0.insert(id, pane);
        }
    }
}

struct Pane {
    wake: Wake,
    listener: SurfaceServer,
    events: mpsc::Receiver<forms::Event>,
    overflow: Arc<AtomicBool>,
    host: Option<Host>,
    capture: crate::surface_host::Visibility,
    restart: crate::surface_host::Restart,
    cell: (u32, u32),
    state: Option<(bool, bool)>,
    form: Option<forms::Form>,
    sockets: socket::Sockets,
}

struct Document {
    id: u64,
    size: CellSize,
    frame: Option<Frame>,
    focused: bool,
    focus_owner: Option<u64>,
    interactive: bool,
}
impl Document {
    fn new(id: u64, size: CellSize, interactive: bool) -> Self {
        Self {
            id,
            size,
            frame: None,
            focused: false,
            focus_owner: None,
            interactive,
        }
    }
    fn focus_from(&mut self, view: u64, focused: bool) -> bool {
        // A late blur from a previous window cannot release the new owner's focus.
        if !focused && self.focus_owner.is_some_and(|owner| owner != view) {
            return false;
        }
        self.focus_owner = focused.then_some(view);
        self.focused = focused;
        true
    }

    fn snapshot(
        &self,
        view: u64,
        pane: PaneId,
        instance: Option<String>,
        budget: &mut usize,
    ) -> Option<Surface> {
        let frame = self.frame.as_ref()?;
        *budget = budget.checked_sub(frame.snapshot_cost())?;
        Some(Surface {
            reuse_png: false,
            pane,
            id: self.id,
            instance,
            size: self.size,
            frame: frame.clone(),
            focused: self.focused && self.focus_owner == Some(view),
            interactive: self.interactive,
        })
    }
}

// A second window's hover or leave would move the same WebView2 pointer,
// potentially interrupting the owner's drag. Wheel input is independent.
fn passive_pointer(input: &Input, focus_owner: Option<u64>) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL as CTRL,
        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT as SHIFT,
    };
    use windows_sys::Win32::UI::{
        Controls::WM_MOUSELEAVE,
        WindowsAndMessaging::{WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL},
    };
    let Input::Mouse { kind, keys, .. } = *input else {
        return false;
    };
    keys & !(CTRL.0 | SHIFT.0) as u32 == 0
        && match kind {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => true,
            WM_MOUSEMOVE | WM_MOUSELEAVE => focus_owner.is_none(),
            _ => false,
        }
}

impl Surfaces {
    // Release before a tab switch makes the old pane ineligible for client input.
    pub fn release_focus(&mut self, view: u64, pane: PaneId) {
        let Some(state) = self.0.get_mut(&pane) else {
            return;
        };
        let documents = state
            .form
            .iter_mut()
            .map(|form| &mut form.document)
            .chain(state.sockets.documents_mut());
        let mut released = Vec::new();
        for doc in documents {
            if doc.focus_owner == Some(view) {
                doc.focus_from(view, false);
                released.push(doc.id);
            }
        }
        for id in released {
            state.socket_focus(id, false);
            if let Some(host) = &state.host
                && let Err(error) = host.send(HostCommand::Input {
                    id,
                    input: Input::Focus(false),
                })
            {
                tracing::warn!("release WebView focus: {error:#}");
            }
        }
    }

    pub fn remove(&mut self, id: PaneId) {
        self.0.remove(&id);
    }

    pub fn snapshots(
        &mut self,
        view: u64,
        pane: PaneId,
        frame: &laztty_core::Frame,
        budget: &mut usize,
        output: &mut Vec<Surface>,
    ) {
        if let Some(state) = self.0.get_mut(&pane) {
            let ids = state
                .sockets
                .snapshot(view, pane, &frame.webviews, budget, output);
            let form_visible = matches!(
                frame.inline_anchor,
                Some(laztty_core::InlineAnchor::Positioned { .. })
            );
            if form_visible && let Some(form) = &state.form {
                output.extend(form.document.snapshot(view, pane, None, budget));
            }
            state.visible(view, ids, form_visible);
        }
    }

    pub fn input(
        &mut self,
        view: u64,
        pane: PaneId,
        id: u64,
        input: Input,
        terminal: &TerminalSession,
    ) -> Result<()> {
        let Some(state) = self.0.get_mut(&pane) else {
            return Ok(());
        };
        let Some(doc) = state.document_mut(id) else {
            return Ok(());
        };
        ensure!(doc.interactive, "read-only surface");
        if let Input::Focus(focused) = &input {
            let transfer = *focused && doc.focus_owner.is_some_and(|owner| owner != view);
            if !doc.focus_from(view, *focused) {
                return Ok(());
            }
            if transfer {
                // The old owner's eventual button-up and IME cancellation
                // no longer apply. Unwind them before the new owner's click.
                state.send(HostCommand::Input {
                    id,
                    input: Input::Focus(false),
                })?;
            }
            state.socket_focus(id, *focused);
        } else if doc.focus_owner != Some(view) && !passive_pointer(&input, doc.focus_owner) {
            // A pane can stay visible after focus moved to its neighbour.
            return Ok(());
        }
        if matches!(input, Input::Cancel) {
            if state
                .form
                .as_ref()
                .is_some_and(|form| form.document.id == id)
            {
                state.finish_form(terminal, Err("The form was cancelled".into()));
                state.wake.ready();
            }
            return Ok(());
        }
        state.send(HostCommand::Input { id, input })
    }

    pub fn update(
        &mut self,
        mux: &SessionMux,
        views: &BTreeMap<u64, View>,
        cell: (u32, u32),
        dirty: &mut Vec<PaneId>,
    ) -> Vec<PaneId> {
        let mut select = Vec::new();
        self.0.retain(|&pane, state| {
            let Some(terminal) = mux.terminal(pane) else {
                return false;
            };
            if state.overflow.load(Ordering::Acquire) {
                tracing::warn!("closing saturated surface IPC for pane {pane}");
                dirty.push(pane);
                return false;
            }
            let active = views.values().any(|view| view.location.pane == pane);
            state.sockets.focused_view = views.iter().find_map(|(&id, view)| {
                (view.location.pane == pane && view.input.focused_on(pane)).then_some(id)
            });
            let visible = views
                .values()
                .any(|view| mux.visible_rect_in(view.location.tab, pane).is_some());
            state.socket_state(active, visible);
            if state.poll(terminal, cell, &mut select, pane) {
                dirty.push(pane);
            }
            if let Some(host) = &state.host {
                state.capture.sync(host, |id| {
                    views
                        .get(&id)
                        .is_some_and(|view| mux.visible_rect_in(view.location.tab, pane).is_some())
                });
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
            if let ServerEvent::Open { owner, .. } = &event {
                let (deadline, expired, wake) = (send.clone(), full.clone(), notify.clone());
                forms::deadline(*owner, move |event| {
                    if deadline.try_send(event).is_err() {
                        expired.store(true, Ordering::Release);
                    }
                    wake.ready();
                });
            }
            if send.try_send(forms::Event::Request(event)).is_err() {
                full.store(true, Ordering::Release);
            }
            notify.ready();
        })?;
        Ok(Self {
            wake,
            listener,
            events,
            overflow,
            host: None,
            capture: Default::default(),
            restart: Default::default(),
            cell: (0, 0),
            state: None,
            form: None,
            sockets: Default::default(),
        })
    }

    fn next_document() -> u64 {
        // A recovered job and the shell that follows it share a pane ID.
        // Delayed input for the former must never reach the latter.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }
    fn visible(&mut self, view: u64, mut ids: Vec<u64>, form_visible: bool) {
        if form_visible && let Some(form) = &self.form {
            ids.push(form.document.id);
        }
        if self.capture.update(view, ids) {
            self.wake.ready();
        }
    }

    fn send(&mut self, cmd: HostCommand) -> Result<()> {
        if self.host.is_none() {
            self.restart.start(&cmd, std::time::Instant::now())?;
            let wake = self.wake.clone();
            self.host = Some(Host::spawn(move || wake.ready())?);
        }
        self.host
            .as_ref()
            .context("missing surface host")?
            .send(cmd)
    }

    fn document_mut(&mut self, id: u64) -> Option<&mut Document> {
        if let Some(form) = self.form.as_mut().filter(|form| form.document.id == id) {
            return Some(&mut form.document);
        }
        self.sockets.document_mut(id)
    }

    fn poll(
        &mut self,
        terminal: &TerminalSession,
        cell: (u32, u32),
        select: &mut Vec<PaneId>,
        pane: PaneId,
    ) -> bool {
        let mut changed = false;
        if self.cell != cell {
            self.cell = cell;
            self.resize_all();
        }
        for index in 0..128 {
            let Ok(event) = self.events.try_recv() else {
                break;
            };
            if index == 127 {
                self.wake.ready();
            }
            changed = true;
            let event = match event {
                forms::Event::Request(event) => event,
                forms::Event::Deadline(owner) => {
                    self.timeout(terminal, owner);
                    continue;
                }
            };
            match event {
                ServerEvent::Open {
                    owner,
                    html,
                    size,
                    ticket,
                    ready,
                    reply,
                } => {
                    if !ready.is_closed() {
                        ready.complete(self.open_form(terminal, owner, html, size, ticket, reply));
                    }
                }
                ServerEvent::Disconnected { owner } => {
                    self.disconnect_form(terminal, owner);
                    self.disconnect_socket(terminal, owner);
                }
                ServerEvent::SelectPane => select.push(pane),
                event => self.socket_event(terminal, event),
            }
        }
        changed |= self.advance_form(terminal);
        self.drain_placements(terminal);
        for index in 0..128 {
            let Some(event) = self.host.as_mut().and_then(|host| host.try_recv()) else {
                break;
            };
            if index == 127 {
                self.wake.ready();
            }
            changed = true;
            self.host_event(terminal, event);
        }
        changed
    }

    fn host_event(&mut self, terminal: &TerminalSession, event: HostEvent) {
        match event {
            HostEvent::Frame { id, frame } => {
                if let Some(doc) = self.document_mut(id) {
                    doc.frame = Some(frame);
                }
            }
            HostEvent::Submitted { id, value } => {
                if self
                    .form
                    .as_ref()
                    .is_some_and(|form| form.document.id == id)
                {
                    self.finish_form(terminal, Ok(value));
                }
            }
            HostEvent::Failed { id } => {
                if self
                    .form
                    .as_ref()
                    .is_some_and(|form| form.document.id == id)
                {
                    self.finish_form(terminal, Err("The WebView2 form failed".into()));
                } else {
                    self.socket_failed(terminal, id);
                }
            }
            HostEvent::Exited => {
                self.host = None;
                self.capture = Default::default();
                self.finish_form(terminal, Err("The WebView2 host exited".into()));
                self.socket_exited(terminal);
            }
            HostEvent::Protocol { id, event } => self.socket_protocol(terminal, id, event),
            HostEvent::Ready { id } => self.socket_ready(id),
        }
    }

    fn resize_all(&mut self) {
        let mut sizes = self.sockets.sizes();
        if let Some(form) = &self.form {
            sizes.push((form.document.id, form.document.size));
        }
        for (id, size) in sizes {
            if let Some(host) = self.host.as_mut() {
                let _ = host.send(HostCommand::Resize {
                    id,
                    size: pixels(size, self.cell),
                });
            }
        }
    }
    fn close(&mut self, id: u64) {
        if let Some(host) = self.host.as_mut() {
            let _ = host.send(HostCommand::Close { id });
        }
    }
}

fn pixels(size: CellSize, (width, height): (u32, u32)) -> (u32, u32) {
    (
        width.saturating_mul(u32::from(size.cols)),
        height.saturating_mul(u32::from(size.rows)),
    )
}
