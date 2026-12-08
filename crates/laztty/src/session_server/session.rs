use super::{
    SessionKey, Wake, input,
    launch::{Geometry, SpawnContext},
    view::{Location, View, fallback_index, tab_order},
};
use crate::{
    session_frame::{MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES, WireFrame},
    session_wire::{Command, Direction, Input, Launch, PaneFrame, Reply, Snapshot, TabSummary},
};
use anyhow::{Context, Result, ensure};
use laztty_core::{Frame, TerminalSession};
use laztty_session::{EndOutcome, Multiplexer, PaneId, PanePlacement, TabId};
use std::{collections::BTreeMap, sync::Mutex, time::Instant};

pub(super) struct Session {
    key: SessionKey,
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
    pub fn open(wake: Wake, launch: Launch) -> Result<Self> {
        let key = wake.event.key.clone();
        let (launch, argv, cwd, geometry) = SpawnContext::new(wake, launch)?;
        let (terminal, program) = launch.start(argv, &cwd, geometry)?;
        let mux = Multiplexer::new(terminal, geometry.grid, cwd, program);
        let last = Location::current(&mux);
        Ok(Self {
            key,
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

    pub fn close(&self) {
        let ended = self.live.lock().unwrap().take();
        drop(ended);
    }

    pub fn output_ready(&self) -> bool {
        let mut guard = self.live.lock().unwrap();
        let Some(live) = guard.as_mut() else {
            return true;
        };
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

    pub fn command(&self, id: u64, layout: Option<u64>, command: Command) -> Result<(Reply, bool)> {
        let mut guard = self.live.lock().unwrap();
        let Some(live) = guard.as_mut() else {
            return Ok((Reply::Ended, true));
        };
        ensure!(
            !command.needs_layout() || layout == Some(live.layout_revision),
            "session layout has changed"
        );
        let (reply, ended) = live.apply(id, command)?;
        if ended {
            *guard = None;
        }
        Ok((reply, ended))
    }

    pub fn poll(&self, id: u64, after: Option<u64>) -> Result<Reply> {
        let capture = {
            let mut guard = self.live.lock().unwrap();
            let Some(live) = guard.as_mut() else {
                return Ok(Reply::Ended);
            };
            live.capture(id, after)?
        };
        match capture {
            Some(capture) => Ok(Reply::Snapshot(capture.encode()?)),
            None => Ok(Reply::Unchanged),
        }
    }
}

impl Live {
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
            Command::CopyOutput { pane, col, row } => {
                ensure!(self.mux.visible_rect(pane).is_some(), "pane is not visible");
                let output = self
                    .mux
                    .session(pane)
                    .context("pane has ended")?
                    .command_output_at(col, i32::from(row));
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
                if let Some(pane) = self.mux.neighbor(layout_direction(direction)) {
                    self.mux.activate(pane);
                    self.remember(id);
                }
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
                if self
                    .mux
                    .adjust_active_split(layout_direction(direction), cells)
                {
                    self.layout_changed();
                    self.mux
                        .resize_all(self.geometry.grid, self.geometry.cell_px)?;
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
        requested: Option<&str>,
        split: Option<Direction>,
    ) -> Result<()> {
        let split = split.map(layout_direction);
        let grid = if let Some(direction) = split {
            let Some(grid) = self.mux.split_size(direction) else {
                return Ok(());
            };
            grid
        } else {
            self.geometry.grid
        };
        let cwd = self.mux.active_directory();
        let cwd = requested.map(|path| cwd.join(path)).unwrap_or(cwd);
        let (terminal, program) = self.launch.start(argv, &cwd, self.geometry.pane(grid))?;
        let previous = self.mux.active_id();
        if let Some(direction) = split {
            ensure!(!self.mux.exited(), "split parent has exited");
            self.mux.split(terminal, cwd, program, direction);
        } else {
            self.mux.add_tab(terminal, cwd, program);
        }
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
        self.remember(id);
        self.layout_changed();
        Ok(())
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
        let panes: Vec<_> = self
            .mux
            .visible_in(tab)
            .into_iter()
            .map(|placement| {
                let frame = self.mux.session(placement.id).unwrap().snapshot();
                (placement, frame)
            })
            .collect();
        let cells: usize = panes.iter().map(|(_, frame)| frame.cells.len()).sum();
        ensure!(
            cells <= MAX_FRAME_CELLS,
            "session snapshot exceeds the cell limit"
        );
        view.image_deadline = panes
            .iter()
            .filter_map(|(_, frame)| frame.next_image_frame)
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
        }))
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
    panes: Vec<(PanePlacement, Frame)>,
}

impl Capture {
    fn encode(self) -> Result<Snapshot> {
        let panes: Vec<_> = self
            .panes
            .into_iter()
            .map(|(pane, frame)| {
                let rect = pane.rect;
                Ok(PaneFrame {
                    id: pane.id,
                    rect: [rect.x, rect.y, rect.w, rect.h],
                    frame: WireFrame::from_frame(&frame)?,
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
        Ok(Snapshot {
            revision: self.revision,
            layout_revision: self.layout_revision,
            grid: self.grid,
            active: self.active,
            tab: self.tab,
            tabs: self.tabs,
            labels: self.labels,
            panes,
        })
    }
}

fn layout_direction(direction: Direction) -> laztty_session::Direction {
    match direction {
        Direction::Left => laztty_session::Direction::Left,
        Direction::Right => laztty_session::Direction::Right,
        Direction::Up => laztty_session::Direction::Above,
        Direction::Down => laztty_session::Direction::Below,
    }
}
