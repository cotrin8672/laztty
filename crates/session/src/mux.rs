//! Session ownership around kukaku's existing split/remove/focus/layout engine.
mod layout;
pub(crate) mod snapshot;
mod terminal;
#[cfg(test)]
mod tests;

use crate::SshHost;
pub use kukaku::Rect as PaneRect;
use kukaku::{LayoutNode, LeafRemoval, Rect};
use layout::{divider_delta, placements};
use laztty_core::TerminalSession;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
pub use terminal::{TabInfo, TabSummary, TerminalSlot};

/// Cardinal direction for splitting, focusing, and resizing panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    #[serde(alias = "left")]
    Left,
    #[serde(alias = "right")]
    Right,
    #[serde(rename = "Up", alias = "up", alias = "Above", alias = "above")]
    Above,
    #[serde(rename = "Down", alias = "down", alias = "Below", alias = "below")]
    Below,
}

impl From<Direction> for kukaku::Direction {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Left => Self::Left,
            Direction::Right => Self::Right,
            Direction::Above => Self::Above,
            Direction::Below => Self::Below,
        }
    }
}

pub type PaneId = u64;
pub const FIRST_PANE_ID: PaneId = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlacePaneError {
    #[error("pane reservation {0} is invalid")]
    InvalidReservation(PaneId),
    #[error("split target pane {0} does not exist")]
    SplitTargetMissing(PaneId),
}

/// A pane identifier claimed before starting its child process.
pub struct PaneReservation(PaneId);

impl PaneReservation {
    pub fn id(&self) -> PaneId {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TabId(u64);

impl TabId {
    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanePlacement {
    pub id: PaneId,
    pub rect: PaneRect,
}

struct Pane<S> {
    session: S,
    rect: PaneRect,
    directory: PathBuf,
    program: PaneProgram,
    focused_at: u64,
}

pub enum PaneProgram {
    Local(String),
    Ssh(SshHost),
    /// A restored SSH leaf has no address and cannot reconnect.
    SshPlaceholder,
}

impl PaneProgram {
    fn as_str(&self) -> &str {
        match self {
            Self::Local(program) => program,
            Self::Ssh(_) | Self::SshPlaceholder => SshHost::EXECUTABLE,
        }
    }

    fn ssh_host(&self) -> Option<&SshHost> {
        match self {
            Self::Local(_) | Self::SshPlaceholder => None,
            Self::Ssh(host) => Some(host),
        }
    }
}

impl From<&str> for PaneProgram {
    fn from(program: &str) -> Self {
        Self::Local(program.into())
    }
}

struct Tab {
    id: TabId,
    layout: LayoutNode<PaneId>,
    active: PaneId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    ClosePane,
    CloseTab,
    ChildExited,
}

/// Panes removed by a single operation, in retirement order.
#[must_use]
pub struct EndOutcome<S = TerminalSession> {
    panes: Vec<PaneId>,
    reason: EndReason,
    // Keep the last PTY alive until its caller has closed the window's
    // Surface connections. It has already been removed from the mux.
    last_session: Option<S>,
}

impl<S> EndOutcome<S> {
    pub fn panes(&self) -> &[PaneId] {
        &self.panes
    }

    pub fn reason(&self) -> EndReason {
        self.reason
    }

    pub fn last_pane(&self) -> Option<PaneId> {
        self.last_session.as_ref().and(self.panes.last().copied())
    }
}

pub struct Multiplexer<S = TerminalSession> {
    panes: BTreeMap<PaneId, Pane<S>>,
    tabs: Vec<Tab>,
    active_tab: usize,
    next_pane_id: PaneId,
    next_tab_id: u64,
    focus_seq: u64,
    size: (u16, u16),
}

impl<S> Multiplexer<S> {
    pub fn new(session: S, size: (u16, u16), directory: PathBuf, program: PaneProgram) -> Self {
        let mut result = Self {
            panes: BTreeMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            next_pane_id: FIRST_PANE_ID,
            next_tab_id: 0,
            focus_seq: 0,
            size,
        };
        result.add_tab(session, directory, program);
        result
    }

    pub fn record_focus(&mut self, id: PaneId) {
        if let Some(pane) = self.panes.get_mut(&id) {
            self.focus_seq = self.focus_seq.wrapping_add(1);
            pane.focused_at = self.focus_seq;
        }
    }

    pub fn reserve_pane(&mut self) -> PaneReservation {
        let pane = PaneReservation(self.next_pane_id);
        self.next_pane_id += 1;
        pane
    }

    /// Places a reserved pane in a new tab or by splitting a specific pane
    /// without changing the multiplexer's active tab or active pane.
    ///
    /// Returns an error without inserting the pane if the reservation is
    /// invalid or `split` targets a pane that no longer exists.
    pub fn place_pane_at(
        &mut self,
        pane: PaneReservation,
        session: S,
        directory: PathBuf,
        program: PaneProgram,
        split: Option<(PaneId, Direction)>,
    ) -> Result<PaneId, PlacePaneError> {
        let id = pane.id();
        if id >= self.next_pane_id || self.panes.contains_key(&id) {
            return Err(PlacePaneError::InvalidReservation(id));
        }
        let target_tab = match split {
            Some((target, direction)) => {
                let index = self
                    .tabs
                    .iter()
                    .position(|tab| tab.layout.contains_pane(target))
                    .ok_or(PlacePaneError::SplitTargetMissing(target))?;
                Some((index, target, direction))
            }
            None => None,
        };
        self.panes.insert(
            id,
            Pane {
                session,
                rect: PaneRect::sized(0, 0),
                directory,
                program,
                focused_at: 0,
            },
        );
        if let Some((tab_index, target, direction)) = target_tab {
            self.tabs[tab_index]
                .layout
                .split_leaf(target, id, direction.into(), 0.5);
        } else {
            let tab_id = TabId(self.next_tab_id);
            self.next_tab_id += 1;
            self.tabs.push(Tab {
                id: tab_id,
                layout: LayoutNode::leaf(id),
                active: id,
            });
        }
        self.layout(self.size);
        Ok(id)
    }

    pub fn place_pane(
        &mut self,
        pane: PaneReservation,
        session: S,
        directory: PathBuf,
        program: PaneProgram,
        split: Option<Direction>,
    ) -> PaneId {
        let target = split.map(|direction| (self.active_id(), direction));
        let id = self
            .place_pane_at(pane, session, directory, program, target)
            .expect("reserved pane and active pane exist");
        self.activate(id);
        id
    }

    pub fn try_active_id(&self) -> Option<PaneId> {
        self.tabs.get(self.active_tab).map(|tab| tab.active)
    }

    #[track_caller]
    pub fn active_id(&self) -> PaneId {
        self.try_active_id().expect("multiplexer is empty")
    }

    pub fn active_tab(&self) -> usize {
        self.active_tab
    }

    pub fn active_tab_id(&self) -> Option<TabId> {
        self.tabs.get(self.active_tab).map(|tab| tab.id)
    }

    pub fn tab_at(&self, index: usize) -> Option<TabId> {
        self.tabs.get(index).map(|tab| tab.id)
    }

    pub fn tab_index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    pub fn tab_for_pane(&self, id: PaneId) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|tab| tab.layout.contains_pane(id))
            .map(|tab| tab.id)
    }

    pub fn tab_active_pane(&self, id: TabId) -> Option<PaneId> {
        self.tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.active)
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    pub fn session(&self, id: PaneId) -> Option<&S> {
        self.panes.get(&id).map(|pane| &pane.session)
    }

    /// Install a started child without moving focus or recreating a closed pane.
    pub fn replace_pane_session(
        &mut self,
        id: PaneId,
        session: S,
        directory: PathBuf,
        program: PaneProgram,
    ) -> Option<S> {
        let pane = self.panes.get_mut(&id)?;
        pane.directory = directory;
        pane.program = program;
        Some(std::mem::replace(&mut pane.session, session))
    }

    #[track_caller]
    pub fn active_program(&self) -> &str {
        self.panes[&self.active_id()].program.as_str()
    }

    pub fn program(&self, id: PaneId) -> Option<&str> {
        self.panes.get(&id).map(|pane| pane.program.as_str())
    }

    pub fn active_ssh_host(&self) -> Option<&SshHost> {
        self.ssh_host(self.try_active_id()?)
    }

    pub fn ssh_host(&self, id: PaneId) -> Option<&SshHost> {
        self.panes.get(&id)?.program.ssh_host()
    }

    #[track_caller]
    pub fn active_rect(&self) -> PaneRect {
        self.panes[&self.active_id()].rect
    }

    /// Current grid placement, including panes on inactive tabs.
    pub fn pane_rect(&self, id: PaneId) -> Option<PaneRect> {
        self.panes.get(&id).map(|pane| pane.rect)
    }

    pub fn visible_rect(&self, id: PaneId) -> Option<PaneRect> {
        let tab = self.active_tab_id()?;
        self.visible_rect_in(tab, id)
    }

    pub fn visible_rect_in(&self, tab: TabId, id: PaneId) -> Option<PaneRect> {
        let pane = self.panes.get(&id)?;
        let tab = self.tabs.iter().find(|t| t.id == tab)?;
        tab.layout.contains_pane(id).then_some(pane.rect)
    }

    pub fn activate(&mut self, id: PaneId) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.layout.contains_pane(id))
        else {
            return false;
        };
        let changed = index != self.active_tab || self.tabs[index].active != id;
        self.active_tab = index;
        self.tabs[index].active = id;
        self.record_focus(id);
        changed
    }

    /// Updates the active pane for the tab containing `id` and records MRU
    /// focus without changing the multiplexer's global `active_tab`.
    pub fn set_tab_active(&mut self, id: PaneId) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.layout.contains_pane(id))
        else {
            return false;
        };
        let changed = self.tabs[index].active != id;
        self.tabs[index].active = id;
        self.record_focus(id);
        changed
    }

    pub fn activate_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() || index == self.active_tab {
            return false;
        }
        self.active_tab = index;
        true
    }

    pub fn try_relative_tab(&self, delta: i32) -> Option<usize> {
        self.relative_tab_from(self.active_tab, delta)
    }

    #[track_caller]
    pub fn relative_tab(&self, delta: i32) -> usize {
        self.try_relative_tab(delta).expect("multiplexer is empty")
    }

    pub fn relative_tab_from(&self, index: usize, delta: i32) -> Option<usize> {
        if index >= self.tabs.len() {
            return None;
        }
        Some((index as i64 + i64::from(delta)).rem_euclid(self.tabs.len() as i64) as usize)
    }

    pub fn relative_tab_of(&self, tab: TabId, delta: i32) -> Option<usize> {
        self.relative_tab_from(self.tab_index_of(tab)?, delta)
    }

    pub fn tab_index(&self, index: isize) -> Option<usize> {
        crate::resolve_tab_index(index, self.tabs.len())
    }

    pub fn add_tab(&mut self, session: S, directory: PathBuf, program: PaneProgram) -> PaneId {
        let pane = self.reserve_pane();
        self.place_pane(pane, session, directory, program, None)
    }

    pub fn split_size(&self, direction: Direction) -> Option<(u16, u16)> {
        self.split_size_for(self.try_active_id()?, direction)
    }

    pub fn split_size_for(&self, id: PaneId, direction: Direction) -> Option<(u16, u16)> {
        let rect = self.panes.get(&id)?.rect;
        let enough = match direction {
            Direction::Left | Direction::Right => rect.w >= 5,
            Direction::Above | Direction::Below => rect.h >= 3,
        };
        if !enough {
            return None;
        }
        let tab = self.tabs.iter().find(|tab| tab.layout.contains_pane(id))?;
        let mut layout = tab.layout.clone();
        layout.split_leaf(id, self.next_pane_id, direction.into(), 0.5);
        let rect = placements(&layout, self.size)
            .into_iter()
            .find(|pane| pane.id == self.next_pane_id)?
            .rect;
        Some((rect.w.max(2), rect.h.max(1)))
    }

    pub fn split(
        &mut self,
        session: S,
        directory: PathBuf,
        program: PaneProgram,
        direction: Direction,
    ) {
        let pane = self.reserve_pane();
        self.place_pane(pane, session, directory, program, Some(direction));
    }

    /// Splits a specific pane without changing the multiplexer's active tab or
    /// active pane.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        session: S,
        directory: PathBuf,
        program: PaneProgram,
        direction: Direction,
    ) -> Option<PaneId> {
        self.tab_for_pane(target)?;
        let pane = self.reserve_pane();
        self.place_pane_at(pane, session, directory, program, Some((target, direction)))
            .ok()
    }

    pub fn neighbor(&self, direction: Direction) -> Option<PaneId> {
        self.neighbor_of(self.try_active_id()?, direction)
    }

    pub fn neighbor_of(&self, target: PaneId, direction: Direction) -> Option<PaneId> {
        let tab = self
            .tabs
            .iter()
            .find(|tab| tab.layout.contains_pane(target))?;
        let rects = tab
            .layout
            .compute_rects(Rect::sized(self.size.0, self.size.1));
        let me = rects.iter().find(|(p, _)| *p == target).map(|(_, r)| *r)?;
        // Prefer the nearest candidate (smallest gap), breaking ties by most
        // recently focused pane so back-and-forth navigation returns to the
        // pane the user came from, then by largest shared edge.
        let mut best: Option<(PaneId, u32, u64, u32)> = None;
        for (pane, r) in rects {
            if pane == target {
                continue;
            }
            let (on_side, gap, overlap) = match direction {
                Direction::Left => (
                    r.right() <= u32::from(me.x),
                    u32::from(me.x).saturating_sub(r.right()),
                    span_overlap(u32::from(r.y), r.bottom(), u32::from(me.y), me.bottom()),
                ),
                Direction::Right => (
                    u32::from(r.x) >= me.right(),
                    u32::from(r.x).saturating_sub(me.right()),
                    span_overlap(u32::from(r.y), r.bottom(), u32::from(me.y), me.bottom()),
                ),
                Direction::Above => (
                    r.bottom() <= u32::from(me.y),
                    u32::from(me.y).saturating_sub(r.bottom()),
                    span_overlap(u32::from(r.x), r.right(), u32::from(me.x), me.right()),
                ),
                Direction::Below => (
                    u32::from(r.y) >= me.bottom(),
                    u32::from(r.y).saturating_sub(me.bottom()),
                    span_overlap(u32::from(r.x), r.right(), u32::from(me.x), me.right()),
                ),
            };
            if on_side && overlap > 0 {
                let focused_at = self.panes.get(&pane).map_or(0, |p| p.focused_at);
                let better = match best {
                    None => true,
                    Some((_, best_gap, best_focus, best_overlap)) => {
                        gap < best_gap
                            || (gap == best_gap
                                && (focused_at > best_focus
                                    || (focused_at == best_focus && overlap > best_overlap)))
                    }
                };
                if better {
                    best = Some((pane, gap, focused_at, overlap));
                }
            }
        }
        best.map(|(p, _, _, _)| p)
    }

    pub fn adjust(&mut self, id: PaneId, direction: Direction, cells: i32) -> bool {
        self.resize_divider(id, direction, cells, false).is_some()
    }

    pub fn adjust_split(&mut self, id: PaneId, direction: Direction, cells: i32) -> bool {
        self.resize_divider(id, direction, cells, true).is_some()
    }

    pub fn adjust_active_split(&mut self, direction: Direction, cells: i32) -> bool {
        let Some(id) = self.try_active_id() else {
            return false;
        };
        self.adjust_split(id, direction, cells)
    }

    fn resize_divider(
        &mut self,
        id: PaneId,
        direction: Direction,
        cells: i32,
        nearest_axis: bool,
    ) -> Option<(usize, LayoutNode<PaneId>)> {
        let tab_index = self
            .tabs
            .iter()
            .position(|tab| tab.layout.contains_pane(id))?;
        let tab = &mut self.tabs[tab_index];
        let (direction, delta) = divider_delta(
            &tab.layout,
            id,
            direction.into(),
            self.size,
            cells,
            nearest_axis,
        )?;
        let before = tab.layout.clone();
        let changed = tab.layout.resize_leaf(id, direction, delta);
        let updated = placements(&tab.layout, self.size);
        if updated
            .iter()
            .any(|pane| pane.rect.w < 2 || pane.rect.h < 1)
        {
            tab.layout = before;
            return None;
        }
        for placement in updated {
            self.panes.get_mut(&placement.id).unwrap().rect = placement.rect;
        }
        changed.then_some((tab_index, before))
    }

    pub fn close_pane(&mut self, id: PaneId) -> EndOutcome<S> {
        self.end_panes([id], EndReason::ClosePane)
    }

    pub fn close_tab(&mut self, id: TabId) -> EndOutcome<S> {
        let panes = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.layout.panes())
            .unwrap_or_default();
        self.end_panes(panes, EndReason::CloseTab)
    }

    #[cfg(test)]
    fn reap_where(&mut self, exited: impl Fn(&S) -> bool) -> EndOutcome<S> {
        self.reap_where_with(exited, |_| true, |_, _| {})
    }

    fn reap_where_with(
        &mut self,
        exited: impl Fn(&S) -> bool,
        ready: impl Fn(PaneId) -> bool,
        before_remove: impl FnOnce(&Self, &[PaneId]),
    ) -> EndOutcome<S> {
        let panes: Vec<_> = self
            .panes
            .iter()
            .filter_map(|(&id, pane)| (exited(&pane.session) && ready(id)).then_some(id))
            .collect();
        if !panes.is_empty() {
            before_remove(self, &panes);
        }
        self.end_panes(panes, EndReason::ChildExited)
    }

    fn end_panes(
        &mut self,
        ids: impl IntoIterator<Item = PaneId>,
        reason: EndReason,
    ) -> EndOutcome<S> {
        let mut outcome = EndOutcome {
            panes: Vec::new(),
            reason,
            last_session: None,
        };
        for id in ids {
            if let Some(session) = self.remove(id) {
                outcome.panes.push(id);
                if self.panes.is_empty() {
                    outcome.last_session = Some(session);
                }
            }
        }
        if !outcome.panes.is_empty() {
            self.layout(self.size);
        }
        outcome
    }

    fn fallback_pane(&self, layout: &LayoutNode<PaneId>) -> PaneId {
        let panes = layout.panes();
        let mut best = panes[0];
        let mut best_focus = self.panes.get(&best).map_or(0, |pane| pane.focused_at);
        for pane in panes.into_iter().skip(1) {
            let focus = self.panes.get(&pane).map_or(0, |pane| pane.focused_at);
            if focus > best_focus {
                best = pane;
                best_focus = focus;
            }
        }
        best
    }

    fn remove(&mut self, id: PaneId) -> Option<S> {
        let index = self
            .tabs
            .iter()
            .position(|tab| tab.layout.contains_pane(id))?;
        let mut new_active = None;
        let removal = self.tabs[index].layout.remove_leaf(id);
        match removal {
            LeafRemoval::WasRoot => {
                self.tabs.remove(index);
                if index < self.active_tab {
                    self.active_tab -= 1;
                } else {
                    self.active_tab = self.active_tab.min(self.tabs.len().saturating_sub(1));
                }
            }
            LeafRemoval::Removed => {
                if self.tabs[index].active == id {
                    let next = self.fallback_pane(&self.tabs[index].layout);
                    self.tabs[index].active = next;
                    new_active = Some(next);
                }
            }
            LeafRemoval::NotFound => return None,
        }
        if let Some(next) = new_active {
            self.record_focus(next);
        }
        self.panes.remove(&id).map(|pane| pane.session)
    }

    pub fn visible(&self) -> Vec<PanePlacement> {
        self.visible_in(self.active_tab)
    }

    pub fn visible_in(&self, index: usize) -> Vec<PanePlacement> {
        self.tabs
            .get(index)
            .map(|tab| {
                tab.layout
                    .panes()
                    .into_iter()
                    .map(|id| PanePlacement {
                        id,
                        rect: self.panes[&id].rect,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn visible_in_tab(&self, id: TabId) -> Vec<PanePlacement> {
        self.tab_index_of(id)
            .map(|index| self.visible_in(index))
            .unwrap_or_default()
    }

    fn layout(&mut self, size: (u16, u16)) {
        self.size = size;
        for tab in &self.tabs {
            for placement in placements(&tab.layout, size) {
                self.panes.get_mut(&placement.id).unwrap().rect = placement.rect;
            }
        }
    }
}

fn span_overlap(a0: u32, a1: u32, b0: u32, b1: u32) -> u32 {
    a1.min(b1).saturating_sub(a0.max(b0))
}
