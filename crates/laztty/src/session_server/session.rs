mod control;

use super::{
    SessionKey, Wake,
    clipboard::Clipboard,
    dnd::DndOutbox,
    input,
    launch::{Geometry, SpawnContext},
    view::{EncodedPaneCells, Location, UpdateWindow, View, fallback_index, tab_order},
};
use crate::session_wire::PaneDnd;
use crate::{
    config::Direction,
    host::dropped_files::shell_paste_text,
    session_frame::{
        CELL_CACHE_BYTES, EncodedCells, MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES, WireFrame,
    },
    session_wire::{
        ClipboardReadPrompt, ClipboardWrite, Command, Control, ControlReply, Input, Launch,
        PaneEvent, PaneFrame, Reply, SHELL_EVENT_QUEUE_CAPACITY, ScrollAck, ShellEventFilter,
        Snapshot, TabSummary, WheelScroll,
    },
};
use anyhow::{Context, Result, ensure};
use laztty_core::{DndEvent, DndInput, Frame, FrameHistory, KittyDropStatus, TerminalSession};
use laztty_session::{
    EndOutcome, FIRST_PANE_ID, Multiplexer, PaneId, PanePlacement, SshHost, TabId,
};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex, time::Instant};

pub(super) struct Session {
    key: SessionKey,
    id: String,
    live: Mutex<Option<Live>>,
    /// Kept outside `live` so terminal workers never wait for the session lock.
    dnd: DndOutbox,
}

struct Live {
    mux: Multiplexer,
    launch: SpawnContext,
    clipboard: Clipboard,
    dnd: DndOutbox,
    geometry: Geometry,
    last: Location,
    views: BTreeMap<u64, View>,
    size_owner: Option<u64>,
    layout_revision: u64,
}

impl Session {
    pub fn open(wake: Wake, id: String, mut launch: Launch) -> Result<Self> {
        let key = wake.key().clone();
        let ssh_host = launch.ssh_host.take();
        let clipboard = Clipboard::default();
        let dnd = DndOutbox::default();
        let (launch, argv, geometry) =
            SpawnContext::new(wake, &id, launch, clipboard.clone(), dnd.clone())?;
        let cwd = launch.directory.clone();
        let (terminal, program, source) =
            launch.start(FIRST_PANE_ID, argv, ssh_host, &cwd, geometry)?;
        let mux = Multiplexer::new(terminal, geometry.grid, cwd, program);
        source.bind(mux.active_id());
        let last = Location::current(&mux);
        Ok(Self {
            key,
            id,
            live: Mutex::new(Some(Live {
                mux,
                launch,
                clipboard,
                dnd: dnd.clone(),
                geometry,
                last,
                views: BTreeMap::new(),
                size_owner: None,
                layout_revision: 1,
            })),
            dnd,
        })
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn control(&self, operation: Control) -> Result<ControlReply> {
        let mut guard = self.live.lock().unwrap();
        let live = guard.as_mut().context("session has ended")?;
        let reply = live.control(operation)?;
        if matches!(
            &reply,
            ControlReply::Created { .. }
                | ControlReply::Focused { moved: true }
                | ControlReply::Resized { resized: true }
        ) {
            for window in live
                .views
                .values_mut()
                .filter_map(|view| view.window.as_mut())
            {
                window.notify();
            }
        }
        Ok(reply)
    }

    pub fn attach(&self, id: u64) -> Result<()> {
        let mut guard = self.live.lock().unwrap();
        let live = guard.as_mut().context("session has ended")?;
        live.views.insert(id, View::new(live.last, live.geometry));
        live.size_owner.get_or_insert(id);
        self.dnd.attach(id);
        Ok(())
    }

    pub fn detach(&self, id: u64) {
        self.dnd.detach(id);
        let mut guard = self.live.lock().unwrap();
        let Some(live) = guard.as_mut() else { return };
        live.clipboard.detach(id);
        if let Some(view) = live.views.remove(&id) {
            view.input.release(&live.mux, &live.views);
            if !view.shell_event_filter.is_empty() {
                live.update_watches();
            }
            live.mux.for_each(|terminal| {
                terminal.forget_attachment_viewport(id);
                // Tell the TUI that this window's drops and drags have ended.
                terminal.kitty_dnd_detach(id);
            });
        }
        if live.size_owner == Some(id) {
            live.size_owner = live.views.first_key_value().map(|(&owner, _)| owner);
            if let Some(owner) = live.size_owner {
                let preferred = live.views[&owner].preferred;
                if let Err(error) = live.apply_geometry(preferred) {
                    eprintln!("laztty: transfer session dimensions: {error:#}");
                }
            }
        }
    }

    pub fn focus_window(&self, id: u64, focused: bool, epoch: u64, transfer: bool) -> Result<()> {
        let guard = self.live.lock().unwrap();
        let live = guard.as_ref().context("session has ended")?;
        let view = live.views.get(&id).context("attachment has ended")?;
        live.clipboard
            .focus(id, view.location.pane, focused.then_some(epoch), transfer);
        Ok(())
    }

    pub fn take_clipboard(&self, id: u64) -> Option<ClipboardWrite> {
        self.live.lock().unwrap().as_ref()?.clipboard.take(id)
    }

    pub fn offer_clipboard_read(&self, id: u64) -> Option<ClipboardReadPrompt> {
        self.live.lock().unwrap().as_ref()?.clipboard.offer_read(id)
    }

    pub fn answer_clipboard_read(&self, id: u64, request: u64, text: Option<String>) {
        let clipboard = match self.live.lock().unwrap().as_ref() {
            Some(live) => live.clipboard.clone(),
            None => return,
        };
        clipboard.answer_read(id, request, text);
    }

    pub fn scroll(&self, id: u64, layout: u64, scroll: WheelScroll) -> Result<()> {
        let mut guard = self.live.lock().unwrap();
        let live = guard.as_mut().context("session has ended")?;
        live.apply_scroll(id, layout, scroll)
    }

    pub fn take_dnd(&self, id: u64) -> Vec<PaneDnd> {
        self.dnd.take(id)
    }

    pub fn watch_shell_events(&self, id: u64, filter: ShellEventFilter) -> Result<()> {
        ensure!(
            filter
                .user_vars
                .iter()
                .all(|name| laztty_core::UserVars::valid_name(name)),
            "invalid user variable name"
        );
        let mut guard = self.live.lock().unwrap();
        let live = guard.as_mut().context("session has ended")?;
        let view = live.views.get_mut(&id).context("attachment has ended")?;
        view.shell_events
            .retain(|event| filter.accepts(&event.event));
        view.shell_event_filter = filter;
        live.update_watches();
        Ok(())
    }

    pub fn watch_view(&self, id: u64, hwnd: u64, peer_pid: u32) -> Result<()> {
        let window = UpdateWindow::new(hwnd, peer_pid)?;
        let mut guard = self.live.lock().unwrap();
        let live = guard.as_mut().context("session has ended")?;
        let view = live.views.get_mut(&id).context("attachment has ended")?;
        view.window = Some(window);
        Ok(())
    }

    pub fn close(&self) {
        let ended = self.live.lock().unwrap().take();
        drop(ended);
    }

    pub fn output_ready(&self) -> bool {
        let mut guard = self.live.lock().unwrap();
        let Some(live) = guard.as_mut() else {
            return true;
        };
        live.collect_shell_events();
        live.mux.for_each(TerminalSession::acknowledge_redraw);
        let previous_tabs = tab_order(&live.mux);
        let outcome = live.mux.reap_exited();
        let ended = live.finish_removal(outcome, &previous_tabs);
        if ended {
            *guard = None;
        } else {
            live.changed();
        }
        ended
    }

    pub fn command(
        &self,
        id: u64,
        layout: Option<u64>,
        source: Option<PaneId>,
        command: Command,
    ) -> Result<(Reply, bool)> {
        let mut guard = self.live.lock().unwrap();
        let Some(live) = guard.as_mut() else {
            return Ok((Reply::Ended, true));
        };
        if let Some(pane) = source {
            if live.focused_view(pane) != Some(id) {
                return Ok((Reply::Ok, false));
            }
        } else {
            ensure!(
                !command.needs_layout() || layout == Some(live.layout_revision),
                "session layout has changed"
            );
        }
        let (reply, ended) = live.apply(id, command)?;
        if ended {
            *guard = None;
        }
        Ok((reply, ended))
    }

    pub fn poll(
        &self,
        id: u64,
        after: Option<u64>,
        scroll: Option<(u64, WheelScroll)>,
    ) -> Result<Reply> {
        let capture = {
            let mut guard = self.live.lock().unwrap();
            let Some(live) = guard.as_mut() else {
                return Ok(Reply::Ended);
            };
            if let Some((layout, scroll)) = scroll {
                live.apply_scroll(id, layout, scroll)?;
            }
            live.capture(id, after)?
        };
        match capture {
            Some(capture) => Ok(Reply::Snapshot(capture.encode()?)),
            None => Ok(Reply::Unchanged),
        }
    }
}

impl Live {
    fn update_watches(&self) {
        let mut filter = ShellEventFilter::default();
        for view in self.views.values() {
            filter
                .user_vars
                .extend(view.shell_event_filter.user_vars.iter().cloned());
            filter.command_finished |= view.shell_event_filter.command_finished;
        }
        self.launch.watch_shell_events(filter);
    }

    fn collect_shell_events(&mut self) {
        for event in self
            .launch
            .shell_events
            .try_iter()
            .take(SHELL_EVENT_QUEUE_CAPACITY)
        {
            if let Some(id) = self.focused_view(event.pane_id) {
                let view = self.views.get_mut(&id).unwrap();
                if view.shell_event_filter.accepts(&event.event)
                    && view.shell_events.len() < SHELL_EVENT_QUEUE_CAPACITY
                {
                    view.shell_events.push(event);
                }
            }
        }
    }

    fn apply_scroll(&mut self, id: u64, layout: u64, scroll: WheelScroll) -> Result<()> {
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        if scroll
            .serial
            .is_some_and(|serial| view.scroll_ack.is_some_and(|ack| ack.serial == serial))
        {
            return Ok(());
        }
        let moved = layout == self.layout_revision
            && self.mux.tab_for_pane(scroll.pane) == Some(view.location.tab)
            && self.mux.session(scroll.pane).is_some_and(|terminal| {
                terminal.scroll_attachment_for_frame(id, scroll.rows, scroll.shift)
            });
        if let Some(serial) = scroll.serial {
            view.scroll_ack = Some(ScrollAck { serial, moved });
        }
        if moved || scroll.serial.is_some() {
            view.changed();
        }
        Ok(())
    }

    fn apply(&mut self, id: u64, command: Command) -> Result<(Reply, bool)> {
        let location = self
            .views
            .get(&id)
            .context("attachment has ended")?
            .location;
        // The mux provides geometry operations about one active pane. Restore
        // the requesting view's selection before using those operations.
        self.mux.activate(location.pane);
        match command {
            Command::Resize { grid, cell_px } => {
                let requested = Geometry::new(grid, cell_px)?;
                self.views.get_mut(&id).unwrap().preferred = requested;
                if self.size_owner == Some(id) {
                    self.apply_geometry(requested)?;
                }
            }
            Command::CopyOutput {
                pane,
                col,
                row,
                scroll_offset,
                screen_revision,
            } => {
                ensure!(self.mux.visible_rect(pane).is_some(), "pane is not visible");
                let output = self
                    .mux
                    .session(pane)
                    .context("pane has ended")?
                    .command_output_from_frame(col, row, scroll_offset, screen_revision);
                return Ok((output.map_or(Reply::Ok, Reply::CopiedOutput), false));
            }
            Command::KittyDnd {
                pane,
                input,
                fallback_paths,
            } => {
                // Pointer requests start transfers and need the pane on screen.
                // Replies of a running transfer follow it across tab changes.
                // A pane that ended or left the screen declines without a notice.
                let pointer = matches!(
                    input,
                    DndInput::Hover { .. } | DndInput::Drop { .. } | DndInput::Gesture { .. }
                );
                let terminal = self
                    .mux
                    .session(pane)
                    .filter(|_| !pointer || self.mux.visible_rect(pane).is_some());
                let failure = match input {
                    DndInput::Hover { hover, .. } => Some(DndEvent::DropStatus {
                        hover,
                        status: KittyDropStatus::Reject,
                    }),
                    DndInput::Drop { transfer, .. } => Some(DndEvent::DropRejected { transfer }),
                    _ => None,
                };
                let is_file_drop =
                    matches!(input, DndInput::Drop { operations, .. } if operations & 1 != 0);
                match terminal.and_then(|terminal| terminal.kitty_dnd(id, input).ok()) {
                    Some(KittyDropStatus::Disabled)
                        if is_file_drop && !fallback_paths.is_empty() =>
                    {
                        let terminal = terminal.unwrap();
                        let program = if terminal.modes().alternate_screen {
                            None
                        } else {
                            self.mux.program(pane)
                        };
                        let text = shell_paste_text(&fallback_paths, program);
                        terminal.clear_selection();
                        terminal.paste(&text)?;
                    }
                    None => {
                        if let Some(failure) = failure {
                            self.dnd.push(id, pane, failure);
                        }
                    }
                    _ => {}
                }
            }
            Command::TakeSize => {
                self.apply_geometry(self.views[&id].preferred)?;
                self.size_owner = Some(id);
            }
            Command::Input {
                pane,
                input,
                follow_selection,
            } => {
                // Requests from one window apply in order, so the view's
                // selection already includes the sender's earlier tab and pane
                // changes. Pointer input stays at the pane it was aimed at.
                let pane = if follow_selection && !matches!(input, Input::Mouse { .. }) {
                    location.pane
                } else {
                    pane
                };
                if input::handle(
                    &self.mux,
                    &mut self.views,
                    id,
                    pane,
                    input,
                    self.geometry.cell_px,
                )? {
                    self.views.get_mut(&id).unwrap().changed();
                }
            }
            Command::FocusPane(pane) => {
                ensure!(self.mux.session(pane).is_some(), "pane has ended");
                self.mux.activate(pane);
                self.remember(id);
            }
            Command::FocusDirection(direction) => {
                self.focus_neighbor(id, direction);
            }
            Command::FocusTab(index) => self.focus_tab(id, index)?,
            Command::RelativeTab(delta) => self.focus_tab(id, self.mux.relative_tab(delta))?,
            Command::NewTab => {
                self.open(id, self.launch.default_command.clone(), None, None, None)?;
            }
            Command::OpenSsh(host) => self.open(id, Vec::new(), Some(host), None, None)?,
            Command::Split(direction) => {
                let ssh_host = self.mux.active_ssh_host().cloned();
                self.open(
                    id,
                    self.launch.default_command.clone(),
                    ssh_host,
                    None,
                    Some(direction),
                )?;
            }
            Command::Open { split, argv, cwd } => {
                self.open(id, argv, None, cwd.as_deref(), split)?
            }
            Command::Adjust { direction, cells } => {
                self.adjust(direction, cells)?;
            }
            Command::AdjustPane {
                pane,
                direction,
                cells,
            } => {
                if self
                    .mux
                    .drag_divider_and_resize(pane, direction.into(), cells)?
                {
                    self.layout_changed();
                }
            }
            Command::ClosePane(pane) => {
                let previous_tabs = tab_order(&self.mux);
                let outcome = self.mux.close_pane(pane);
                return Ok((Reply::Ok, self.finish_removal(outcome, &previous_tabs)));
            }
            Command::CloseTab { pane } => {
                if let Some(tab) = self.mux.tab_for_pane(pane) {
                    let previous_tabs = tab_order(&self.mux);
                    let outcome = self.mux.close_tab(tab);
                    return Ok((Reply::Ok, self.finish_removal(outcome, &previous_tabs)));
                }
            }
        }
        Ok((Reply::Ok, false))
    }

    fn apply_geometry(&mut self, geometry: Geometry) -> Result<()> {
        if self.geometry != geometry {
            if let Err(error) = self.mux.resize_all(geometry.grid, geometry.cell_px) {
                let _ = self
                    .mux
                    .resize_all(self.geometry.grid, self.geometry.cell_px);
                return Err(error);
            }
            self.geometry = geometry;
            self.layout_changed();
        }
        Ok(())
    }

    fn open(
        &mut self,
        id: u64,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        requested: Option<&str>,
        split: Option<Direction>,
    ) -> Result<()> {
        let cwd = resolve_cwd(self.mux.active_directory(), requested);
        if self.open_pane(argv, ssh_host, cwd, split)?.is_some() {
            self.remember(id);
            self.layout_changed();
        }
        Ok(())
    }

    fn open_pane(
        &mut self,
        argv: Vec<String>,
        ssh_host: Option<SshHost>,
        cwd: PathBuf,
        split: Option<Direction>,
    ) -> Result<Option<PaneId>> {
        let split = split.map(Into::into);
        let grid = if let Some(direction) = split {
            let Some(grid) = self.mux.split_size(direction) else {
                return Ok(None);
            };
            grid
        } else {
            self.geometry.grid
        };
        let reservation = self.mux.reserve_pane();
        let pane_id = reservation.id();
        let (terminal, program, source) =
            self.launch
                .start(pane_id, argv, ssh_host, &cwd, self.geometry.pane(grid))?;
        let previous = self.mux.active_id();
        if split.is_some() {
            ensure!(!self.mux.exited(), "split parent has exited");
        }
        self.mux
            .place_pane(reservation, terminal, cwd, program, split);
        if let Err(error) = self
            .mux
            .resize_all(self.geometry.grid, self.geometry.cell_px)
        {
            drop(self.mux.close_pane(self.mux.active_id()));
            self.mux.activate(previous);
            let _ = self
                .mux
                .resize_all(self.geometry.grid, self.geometry.cell_px);
            return Err(error);
        }
        source.bind(pane_id);
        Ok(Some(pane_id))
    }

    fn focus_neighbor(&mut self, id: u64, direction: Direction) -> bool {
        let Some(pane) = self.mux.neighbor(direction.into()).filter(|&pane| {
            self.mux
                .session(pane)
                .is_some_and(|terminal| !terminal.exited())
        }) else {
            return false;
        };
        self.mux.activate(pane);
        self.remember(id);
        true
    }

    fn adjust(&mut self, direction: Direction, cells: i32) -> Result<bool> {
        self.adjust_pane(self.mux.active_id(), direction, cells)
    }

    fn adjust_pane(&mut self, pane_id: PaneId, direction: Direction, cells: i32) -> Result<bool> {
        let resized = self
            .mux
            .adjust_pane_and_resize(pane_id, direction.into(), cells)?;
        if resized {
            self.layout_changed();
        }
        Ok(resized)
    }

    fn finish_removal(&mut self, outcome: EndOutcome, previous_tabs: &[TabId]) -> bool {
        for &pane in outcome.panes() {
            self.dnd.end_pane(pane);
        }
        if outcome.last_pane().is_some() {
            return true;
        }
        if !outcome.panes().is_empty() {
            for (&id, view) in &mut self.views {
                view.repair(&mut self.mux, previous_tabs);
                self.clipboard.select(id, view.location.pane);
            }
            let ids: Vec<_> = self.views.keys().copied().collect();
            for id in ids {
                input::align_focus(&self.mux, &mut self.views, id);
            }
            if self.mux.session(self.last.pane).is_none() {
                let index = fallback_index(&self.mux, self.last, previous_tabs);
                self.mux.activate_tab(index);
                self.last = Location::current(&self.mux);
            }
            if let Err(error) = self
                .mux
                .resize_all(self.geometry.grid, self.geometry.cell_px)
            {
                eprintln!("laztty: resize surviving session panes: {error:#}");
            }
            self.layout_changed();
        }
        false
    }

    fn focus_tab(&mut self, id: u64, index: usize) -> Result<()> {
        ensure!(index < self.mux.tab_count(), "tab has ended");
        self.views[&id].choose_tab(&mut self.mux, index);
        self.remember(id);
        Ok(())
    }

    fn remember(&mut self, id: u64) {
        let view = self.views.get_mut(&id).unwrap();
        let previous = view.location.pane;
        view.select(&self.mux);
        if previous != view.location.pane {
            view.input.release_buttons(&self.mux);
        }
        self.last = view.location;
        self.clipboard.select(id, view.location.pane);
        view.changed();
        input::align_focus(&self.mux, &mut self.views, id);
    }

    fn changed(&mut self) {
        for view in self.views.values_mut() {
            view.changed();
        }
    }

    fn layout_changed(&mut self) {
        for view in self.views.values_mut() {
            view.input.release_buttons(&self.mux);
        }
        self.layout_revision = self.layout_revision.wrapping_add(1);
        self.changed();
    }

    fn capture(&mut self, id: u64, after: Option<u64>) -> Result<Option<Capture>> {
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        if let Some(window) = &mut view.window {
            window.pending = false;
        }
        if after == Some(view.revision) {
            if view.image_deadline.is_none_or(|time| time > Instant::now()) {
                return Ok(None);
            }
            view.changed();
        }
        let tab = self
            .mux
            .tab_index_of(view.location.tab)
            .context("attachment tab has ended")?;
        let labels = self
            .mux
            .tab_info_for(tab, |index, id| view.pane_for(&self.mux, index, id))
            .map(|tab| TabSummary {
                directory: tab.directory,
                program: tab.program,
                program_status: tab.program_status,
                progress: tab.progress,
                ssh_host: tab.ssh_host,
            })
            .collect();
        // Keep the established wire cell limit even for very large grids.
        let mut overscan_budget =
            MAX_FRAME_CELLS - usize::from(self.geometry.grid.0) * usize::from(self.geometry.grid.1);
        let panes: Vec<_> = self
            .mux
            .visible_in(tab)
            .into_iter()
            .map(|placement| {
                let terminal = self.mux.session(placement.id).unwrap();
                let (frame, history) = terminal
                    .frame_for_attachment(id, usize::from(placement.rect.w) <= overscan_budget);
                if let Some(preceding) = &frame.preceding {
                    overscan_budget = overscan_budget.saturating_sub(preceding.cells.len());
                }
                (placement, frame, history)
            })
            .collect();
        let cells: usize = panes.iter().map(|(_, frame, _)| frame.cells.len()).sum();
        ensure!(
            cells <= MAX_FRAME_CELLS,
            "session snapshot exceeds the cell limit"
        );
        view.image_deadline = panes
            .iter()
            .filter_map(|(_, frame, _)| frame.next_image_frame)
            .min();
        Ok(Some(Capture {
            encoded_cells: view.encoded_cells.clone(),
            revision: view.revision,
            layout_revision: self.layout_revision,
            grid: self.geometry.grid,
            active: view.location.pane,
            tab,
            tabs: self.mux.tab_count(),
            labels,
            panes,
            scroll_ack: view.scroll_ack,
            shell_events: std::mem::take(&mut view.shell_events),
        }))
    }
}

fn resolve_cwd(directory: PathBuf, requested: Option<&str>) -> PathBuf {
    match requested {
        Some(path) => directory.join(path),
        None => directory,
    }
}

struct Capture {
    encoded_cells: EncodedPaneCells,
    revision: u64,
    layout_revision: u64,
    grid: (u16, u16),
    active: PaneId,
    tab: usize,
    tabs: usize,
    labels: Vec<TabSummary>,
    panes: Vec<(PanePlacement, Frame, FrameHistory)>,
    scroll_ack: Option<ScrollAck>,
    shell_events: Vec<PaneEvent>,
}

impl Capture {
    fn encode(mut self) -> Result<Snapshot> {
        // This lock belongs to this attachment's encoding cache. The live
        // session lock is already released and other attachments can encode.
        let mut cache = self.encoded_cells.lock().unwrap();
        let panes = encode_panes(&self.panes, &cache).or_else(|error| {
            // Keep the viewport available when its optional preceding rows
            // take a valid snapshot past the wire limits.
            let mut trimmed = false;
            for (_, frame, _) in &mut self.panes {
                trimmed |= frame.omit_preceding();
            }
            if trimmed {
                encode_panes(&self.panes, &cache)
            } else {
                Err(error)
            }
        })?;
        let mut previous = std::mem::take(&mut *cache);
        let mut remaining = CELL_CACHE_BYTES;
        *cache = panes
            .iter()
            .zip(self.panes)
            .filter_map(|(pane, (_, frame, _))| {
                let cells = pane.frame.cache_encoded_cells(
                    frame,
                    previous.remove(&pane.id),
                    &mut remaining,
                )?;
                Some((pane.id, cells))
            })
            .collect();
        Ok(Snapshot {
            revision: self.revision,
            layout_revision: self.layout_revision,
            grid: self.grid,
            active: self.active,
            tab: self.tab,
            tabs: self.tabs,
            labels: self.labels,
            panes,
            scroll_ack: self.scroll_ack,
            shell_events: self.shell_events,
        })
    }
}

fn encode_panes(
    panes: &[(PanePlacement, Frame, FrameHistory)],
    cache: &BTreeMap<PaneId, EncodedCells>,
) -> Result<Vec<PaneFrame>> {
    let mut remaining_images = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let panes: Vec<_> = panes
        .iter()
        .map(|(pane, frame, history)| {
            let rect = pane.rect;
            Ok(PaneFrame {
                id: pane.id,
                rect: [rect.x, rect.y, rect.w, rect.h],
                frame: WireFrame::encode(frame, &mut remaining_images, cache.get(&pane.id))?,
                history_rows: history.rows,
                screen_revision: history.screen_revision,
            })
        })
        .collect::<Result<_>>()?;
    let cells: usize = panes.iter().map(|pane| pane.frame.cell_count()).sum();
    ensure!(
        cells <= MAX_FRAME_CELLS,
        "session snapshot exceeds the cell limit"
    );
    let text: usize = panes.iter().map(|pane| pane.frame.text_byte_count()).sum();
    ensure!(
        text <= MAX_FRAME_TEXT_BYTES,
        "session snapshot exceeds the text limit"
    );
    Ok(panes)
}
