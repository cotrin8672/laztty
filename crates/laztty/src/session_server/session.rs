mod control;

use super::{
    SessionKey, Wake, input,
    launch::{Geometry, SpawnContext},
    view::{Location, UpdateWindow, View, fallback_index, tab_order},
};
use crate::{
    config::Direction,
    session_frame::{MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES, WireFrame},
    session_wire::{
        Command, Control, ControlReply, Input, Launch, PaneFrame, Reply, ScrollAck, Snapshot,
        TabSummary, USER_VAR_QUEUE_CAPACITY, UserVarEvent, WheelScroll,
    },
};
use anyhow::{Context, Result, ensure};
use laztty_core::{Frame, FrameHistory, TerminalSession};
use laztty_session::{EndOutcome, FIRST_PANE_ID, Multiplexer, PaneId, PanePlacement, TabId};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
    time::Instant,
};

pub(super) struct Session {
    key: SessionKey,
    id: String,
    live: Mutex<Option<Live>>,
}

struct Live {
    mux: Multiplexer,
    launch: SpawnContext,
    geometry: Geometry,
    last: Location,
    views: BTreeMap<u64, View>,
    size_owner: Option<u64>,
    revision: u64,
    layout_revision: u64,
}

impl Session {
    pub fn open(wake: Wake, id: String, launch: Launch) -> Result<Self> {
        let key = wake.key().clone();
        let (launch, argv, geometry) = SpawnContext::new(wake, &id, launch)?;
        let cwd = launch.directory.clone();
        let (terminal, program) = launch.start(FIRST_PANE_ID, argv, &cwd, geometry)?;
        let mux = Multiplexer::new(terminal, geometry.grid, cwd, program);
        let last = Location::current(&mux);
        Ok(Self {
            key,
            id,
            live: Mutex::new(Some(Live {
                mux,
                launch,
                geometry,
                last,
                views: BTreeMap::new(),
                size_owner: None,
                revision: 1,
                layout_revision: 1,
            })),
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
        let before = live.revision;
        let reply = live.control(operation)?;
        if live.revision != before {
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
        Ok(())
    }

    pub fn detach(&self, id: u64) {
        let mut guard = self.live.lock().unwrap();
        let Some(live) = guard.as_mut() else { return };
        if let Some(view) = live.views.remove(&id) {
            view.input.release(&live.mux, &live.views);
            if !view.user_var_names.is_empty() {
                live.update_watches();
            }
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

    pub fn watch_user_vars(&self, id: u64, names: BTreeSet<String>) -> Result<()> {
        ensure!(
            names
                .iter()
                .all(|name| laztty_core::UserVars::valid_name(name)),
            "invalid user variable name"
        );
        let mut guard = self.live.lock().unwrap();
        let live = guard.as_mut().context("session has ended")?;
        let view = live.views.get_mut(&id).context("attachment has ended")?;
        view.user_var_events
            .retain(|event| names.contains(&event.name));
        view.user_var_names = names;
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
        live.collect_user_vars();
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
        self.launch.watch_user_vars(
            self.views
                .values()
                .flat_map(|view| view.user_var_names.iter().cloned())
                .collect(),
        );
    }

    fn collect_user_vars(&mut self) {
        for event in self
            .launch
            .user_vars
            .try_iter()
            .take(USER_VAR_QUEUE_CAPACITY)
        {
            if let Some(id) = self.focused_view(event.pane_id) {
                let view = self.views.get_mut(&id).unwrap();
                if view.user_var_names.contains(&event.name)
                    && view.user_var_events.len() < USER_VAR_QUEUE_CAPACITY
                {
                    view.user_var_events.push(event);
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
                terminal.scroll_history_for_frame(scroll.rows, scroll.shift)
            });
        if let Some(serial) = scroll.serial {
            view.scroll_ack = Some(ScrollAck { serial, moved });
        }
        if moved || scroll.serial.is_some() {
            self.changed();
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
            Command::TakeSize => {
                self.apply_geometry(self.views[&id].preferred)?;
                self.size_owner = Some(id);
            }
            Command::Input { pane, input } => {
                let focus = matches!(input, Input::Focus(_));
                input::handle(
                    &self.mux,
                    &mut self.views,
                    id,
                    pane,
                    input,
                    self.geometry.cell_px,
                )?;
                if focus {
                    self.changed();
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
            Command::NewTab => self.open(id, self.launch.default_command.clone(), None, None)?,
            Command::Split(direction) => {
                self.open(
                    id,
                    self.launch.default_command.clone(),
                    None,
                    Some(direction),
                )?;
            }
            Command::Open { split, argv, cwd } => self.open(id, argv, cwd.as_deref(), split)?,
            Command::Adjust { direction, cells } => {
                self.adjust(direction, cells)?;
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
        requested: Option<&str>,
        split: Option<Direction>,
    ) -> Result<()> {
        let cwd = resolve_cwd(self.mux.active_directory(), requested);
        if self.open_pane(argv, cwd, split)?.is_some() {
            self.remember(id);
            self.layout_changed();
        }
        Ok(())
    }

    fn open_pane(
        &mut self,
        argv: Vec<String>,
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
        let (terminal, program) =
            self.launch
                .start(pane_id, argv, &cwd, self.geometry.pane(grid))?;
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
        let resized = self.mux.adjust_and_resize(direction.into(), cells)?;
        if resized {
            self.layout_changed();
        }
        Ok(resized)
    }

    fn finish_removal(&mut self, outcome: EndOutcome, previous_tabs: &[TabId]) -> bool {
        if outcome.last_pane().is_some() {
            return true;
        }
        if !outcome.panes().is_empty() {
            for view in self.views.values_mut() {
                view.repair(&mut self.mux, previous_tabs);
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
        input::align_focus(&self.mux, &mut self.views, id);
        self.changed();
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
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
        if after == Some(self.revision) {
            if view.image_deadline.is_none_or(|time| time > Instant::now()) {
                return Ok(None);
            }
            self.revision = self.revision.wrapping_add(1);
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
                let (frame, history) =
                    terminal.frame_with_history(usize::from(placement.rect.w) <= overscan_budget);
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
            revision: self.revision,
            layout_revision: self.layout_revision,
            grid: self.geometry.grid,
            active: view.location.pane,
            tab,
            tabs: self.mux.tab_count(),
            labels,
            panes,
            scroll_ack: view.scroll_ack,
            user_var_events: std::mem::take(&mut view.user_var_events),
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
    revision: u64,
    layout_revision: u64,
    grid: (u16, u16),
    active: PaneId,
    tab: usize,
    tabs: usize,
    labels: Vec<TabSummary>,
    panes: Vec<(PanePlacement, Frame, FrameHistory)>,
    scroll_ack: Option<ScrollAck>,
    user_var_events: Vec<UserVarEvent>,
}

impl Capture {
    fn encode(mut self) -> Result<Snapshot> {
        let panes = encode_panes(&self.panes).or_else(|error| {
            // Keep the viewport available when its optional preceding rows
            // take a valid snapshot past the wire limits.
            let mut trimmed = false;
            for (_, frame, _) in &mut self.panes {
                if frame.preceding.take().is_some() {
                    frame.scroll_fraction = 0.;
                    trimmed = true;
                }
            }
            if trimmed {
                encode_panes(&self.panes)
            } else {
                Err(error)
            }
        })?;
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
            user_var_events: self.user_var_events,
        })
    }
}

fn encode_panes(panes: &[(PanePlacement, Frame, FrameHistory)]) -> Result<Vec<PaneFrame>> {
    let panes: Vec<_> = panes
        .iter()
        .map(|(pane, frame, history)| {
            let rect = pane.rect;
            Ok(PaneFrame {
                id: pane.id,
                rect: [rect.x, rect.y, rect.w, rect.h],
                frame: WireFrame::from_frame(frame)?,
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
