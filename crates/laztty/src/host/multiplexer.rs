//! Session ownership around kukaku's existing split/remove/focus/layout engine.
use crate::config::Direction;
use anyhow::Result;
pub(super) use kukaku::Rect as PaneRect;
use kukaku::{LayoutNode, LeafRemoval, Rect, SplitOrientation};
use laztty_core::TerminalSession;
use std::{collections::BTreeMap, ops::Deref, path::PathBuf};

pub(super) type PaneId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PanePlacement {
    pub id: PaneId,
    pub rect: PaneRect,
}

struct Pane<S> {
    session: S,
    rect: PaneRect,
    pty_size: (u16, u16),
    directory: PathBuf,
    program: String,
}

struct Tab {
    layout: LayoutNode<PaneId>,
    active: PaneId,
}

pub(super) struct Multiplexer<S = TerminalSession> {
    panes: BTreeMap<PaneId, Pane<S>>,
    tabs: Vec<Tab>,
    active_tab: usize,
    next_id: PaneId,
    size: (u16, u16),
}

impl<S> Multiplexer<S> {
    pub fn new(session: S, size: (u16, u16), directory: PathBuf, program: String) -> Self {
        let mut result = Self {
            panes: BTreeMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            next_id: 0,
            size,
        };
        result.add_tab(session, directory, program);
        result
    }

    fn insert(&mut self, session: S, directory: PathBuf, program: String) -> PaneId {
        let id = self.next_id;
        self.next_id += 1;
        self.panes.insert(
            id,
            Pane {
                session,
                rect: PaneRect::sized(0, 0),
                pty_size: self.size,
                directory,
                program,
            },
        );
        id
    }

    pub fn active_id(&self) -> PaneId {
        self.tabs[self.active_tab].active
    }

    pub fn active_tab(&self) -> usize {
        self.active_tab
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

    pub fn active_program(&self) -> &str {
        &self.panes[&self.active_id()].program
    }

    pub fn program(&self, id: PaneId) -> Option<&str> {
        self.panes.get(&id).map(|pane| pane.program.as_str())
    }

    pub fn active_rect(&self) -> PaneRect {
        self.panes[&self.active_id()].rect
    }

    pub fn visible_rect(&self, id: PaneId) -> Option<PaneRect> {
        let pane = self.panes.get(&id)?;
        self.tabs[self.active_tab]
            .layout
            .contains_pane(id)
            .then_some(pane.rect)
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
        changed
    }

    pub fn activate_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() || index == self.active_tab {
            return false;
        }
        self.active_tab = index;
        true
    }

    pub fn relative_tab(&self, delta: i32) -> usize {
        (self.active_tab as i64 + i64::from(delta)).rem_euclid(self.tabs.len() as i64) as usize
    }

    pub fn tab_index(&self, index: isize) -> Option<usize> {
        // Match WezTerm: negative indices count from the end and saturate at
        // the first tab. Positive indices beyond the last tab do nothing.
        let index = if index < 0 {
            self.tabs.len().saturating_sub(index.unsigned_abs())
        } else {
            index as usize
        };
        (index < self.tabs.len()).then_some(index)
    }

    pub fn add_tab(&mut self, session: S, directory: PathBuf, program: String) -> PaneId {
        let id = self.insert(session, directory, program);
        self.tabs.push(Tab {
            layout: LayoutNode::leaf(id),
            active: id,
        });
        self.active_tab = self.tabs.len() - 1;
        self.layout(self.size);
        id
    }

    pub fn split_size(&self, direction: Direction) -> Option<(u16, u16)> {
        let rect = self.active_rect();
        let enough = match direction {
            Direction::Left | Direction::Right => rect.w >= 5,
            Direction::Up | Direction::Down => rect.h >= 3,
        };
        if !enough {
            return None;
        }
        let mut layout = self.tabs[self.active_tab].layout.clone();
        layout.split_leaf(
            self.active_id(),
            self.next_id,
            layout_direction(direction),
            0.5,
        );
        let rect = placements(&layout, self.size)
            .into_iter()
            .find(|pane| pane.id == self.next_id)?
            .rect;
        Some((rect.w.max(2), rect.h.max(1)))
    }

    pub fn split(&mut self, session: S, directory: PathBuf, program: String, direction: Direction) {
        let origin = self.active_id();
        let id = self.insert(session, directory, program);
        let tab = &mut self.tabs[self.active_tab];
        tab.layout
            .split_leaf(origin, id, layout_direction(direction), 0.5);
        tab.active = id;
        self.layout(self.size);
    }

    pub fn neighbor(&self, direction: Direction) -> Option<PaneId> {
        self.tabs[self.active_tab].layout.neighbor(
            self.active_id(),
            layout_direction(direction),
            Rect::sized(self.size.0, self.size.1),
        )
    }

    pub fn adjust(&mut self, id: PaneId, direction: Direction, cells: i32) -> bool {
        self.resize_divider(id, direction, cells, false)
    }

    pub fn adjust_active_split(&mut self, direction: Direction, cells: i32) -> bool {
        self.resize_divider(self.active_id(), direction, cells, true)
    }

    fn resize_divider(
        &mut self,
        id: PaneId,
        direction: Direction,
        cells: i32,
        nearest_axis: bool,
    ) -> bool {
        let tab = &mut self.tabs[self.active_tab];
        let bounds = Rect::sized(self.size.0, self.size.1);
        let direction = layout_direction(direction);
        let Some((direction, delta)) =
            divider_delta(&tab.layout, id, direction, bounds, cells, nearest_axis)
        else {
            return false;
        };
        let before = tab.layout.clone();
        let changed = tab.layout.resize_leaf(id, direction, delta);
        if placements(&tab.layout, self.size)
            .iter()
            .any(|pane| pane.rect.w < 2 || pane.rect.h < 1)
        {
            tab.layout = before;
            return false;
        }
        self.layout(self.size);
        changed
    }

    /// Returns false only when closing this pane would empty the window.
    /// Keep that final session owned until Host drops, so active access stays valid.
    pub fn remove(&mut self, id: PaneId) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.layout.contains_pane(id))
        else {
            return true;
        };
        let last_tab = self.tabs.len() == 1;
        let tab = &mut self.tabs[index];
        match tab.layout.remove_leaf(id) {
            LeafRemoval::WasRoot if last_tab => return false,
            LeafRemoval::WasRoot => {
                self.tabs.remove(index);
                if index < self.active_tab {
                    self.active_tab -= 1;
                } else {
                    self.active_tab = self.active_tab.min(self.tabs.len() - 1);
                }
            }
            LeafRemoval::Removed => {
                if tab.active == id {
                    tab.active = tab.layout.panes()[0];
                }
            }
            LeafRemoval::NotFound => return true,
        }
        self.panes.remove(&id);
        self.layout(self.size);
        true
    }

    pub fn active_tab_panes(&self) -> Vec<PaneId> {
        self.tabs[self.active_tab].layout.panes()
    }

    pub fn visible(&self) -> Vec<PanePlacement> {
        placements(&self.tabs[self.active_tab].layout, self.size)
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

impl Multiplexer {
    pub fn resize_all(&mut self, size: (u16, u16)) -> Result<()> {
        self.layout(size);
        for pane in self.panes.values_mut() {
            let size = (pane.rect.w.max(2), pane.rect.h.max(1));
            if pane.pty_size != size {
                pane.session.resize(size.0, size.1)?;
                pane.pty_size = size;
            }
        }
        Ok(())
    }

    pub fn for_each(&self, mut visit: impl FnMut(&TerminalSession)) {
        for pane in self.panes.values() {
            visit(&pane.session);
        }
    }

    pub fn tab_labels(&self) -> Vec<crate::status_line::TabLabel> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let pane = &self.panes[&tab.active];
                crate::status_line::TabLabel {
                    index,
                    active: index == self.active_tab,
                    directory: pane.session.display_directory().map_or_else(
                        || pane.directory.to_string_lossy().into_owned(),
                        |s| s.to_string(),
                    ),
                    program: pane.program.clone(),
                    program_status: pane.session.program_status_summary(),
                }
            })
            .collect()
    }

    pub fn active_directory(&self) -> PathBuf {
        let pane = &self.panes[&self.active_id()];
        pane.session
            .working_directory()
            .unwrap_or_else(|| pane.directory.clone())
    }

    /// Clear inactive sessions' dirty notifications too: otherwise their first
    /// output would keep later output/exit notifications coalesced indefinitely.
    pub fn drain_inactive(&self) {
        let active = self.active_id();
        for (&id, pane) in &self.panes {
            if id != active {
                pane.session.acknowledge_redraw();
            }
        }
    }

    pub fn reap_exited(&mut self) -> bool {
        let exited: Vec<_> = self
            .panes
            .iter()
            .filter_map(|(&id, pane)| pane.session.exited().then_some(id))
            .collect();
        for id in exited {
            if !self.remove(id) {
                return true;
            }
        }
        false
    }
}

impl Deref for Multiplexer {
    type Target = TerminalSession;
    fn deref(&self) -> &Self::Target {
        &self.panes[&self.active_id()].session
    }
}

fn placements(layout: &LayoutNode<PaneId>, size: (u16, u16)) -> Vec<PanePlacement> {
    layout
        .compute_rects(Rect::sized(size.0, size.1))
        .into_iter()
        .map(|(id, rect)| PanePlacement {
            id,
            rect: PaneRect {
                w: rect
                    .w
                    .saturating_sub(u16::from(rect.right() < u32::from(size.0))),
                h: rect
                    .h
                    .saturating_sub(u16::from(rect.bottom() < u32::from(size.1))),
                ..rect
            },
        })
        .collect()
}

fn layout_direction(direction: Direction) -> kukaku::Direction {
    match direction {
        Direction::Left => kukaku::Direction::Left,
        Direction::Right => kukaku::Direction::Right,
        Direction::Up => kukaku::Direction::Above,
        Direction::Down => kukaku::Direction::Below,
    }
}

// kukaku owns divider selection/mutation. This adapter finds the chosen
// divider's extent so a configured resize count remains measured in cells.
fn divider_delta(
    layout: &LayoutNode<PaneId>,
    id: PaneId,
    direction: kukaku::Direction,
    bounds: Rect,
    cells: i32,
    nearest_axis: bool,
) -> Option<(kukaku::Direction, f32)> {
    let LayoutNode::Split {
        orientation,
        ratio,
        a,
        b,
    } = layout
    else {
        return None;
    };
    let in_a = a.contains_pane(id);
    let in_b = b.contains_pane(id);
    if !in_a && !in_b {
        return None;
    }
    let vertical = *orientation == SplitOrientation::Vertical;
    let extent = if vertical { bounds.w } else { bounds.h };
    let first = ((f32::from(extent) * ratio.get()).round() as u16).clamp(
        u16::from(extent > 1),
        extent.saturating_sub(u16::from(extent > 1)),
    );
    let child_bounds = if vertical {
        if in_a {
            Rect::new(bounds.x, bounds.y, first, bounds.h)
        } else {
            Rect::new(
                bounds.x.saturating_add(first),
                bounds.y,
                extent - first,
                bounds.h,
            )
        }
    } else if in_a {
        Rect::new(bounds.x, bounds.y, bounds.w, first)
    } else {
        Rect::new(
            bounds.x,
            bounds.y.saturating_add(first),
            bounds.w,
            extent - first,
        )
    };
    divider_delta(
        if in_a { a } else { b },
        id,
        direction,
        child_bounds,
        cells,
        nearest_axis,
    )
    .or_else(|| {
        let toward_b = matches!(
            direction,
            kukaku::Direction::Right | kukaku::Direction::Below
        );
        if *orientation != direction.orientation()
            || (!nearest_axis && in_a != toward_b)
            || extent <= 1
        {
            return None;
        }
        // Start from the divider's displayed cell. Accumulating fractions from
        // an odd-sized 50/50 split can otherwise skip a cell on repeated presses.
        let sign = if toward_b { 1.0 } else { -1.0 };
        let target = f32::from(first) + sign * cells as f32;
        let edge = match (vertical, in_a) {
            (true, true) => kukaku::Direction::Right,
            (true, false) => kukaku::Direction::Left,
            (false, true) => kukaku::Direction::Below,
            (false, false) => kukaku::Direction::Above,
        };
        let growth = if in_a { 1.0 } else { -1.0 };
        Some((edge, growth * (target / f32::from(extent) - ratio.get())))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mux() -> Multiplexer<()> {
        Multiplexer::new((), (81, 25), PathBuf::from("C:/first"), "nu".into())
    }

    #[test]
    fn keyboard_moves_nearest_divider_in_both_directions() {
        let mut mux = mux();
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        let original = mux.active_rect();
        assert!(mux.adjust_active_split(Direction::Right, 1));
        assert_eq!(mux.active_rect().x, original.x + 1);
        assert_eq!(mux.active_rect().w, original.w - 1);
        assert!(mux.adjust_active_split(Direction::Left, 1));
        assert_eq!(mux.active_rect(), original);
    }

    #[test]
    fn repeated_resize_moves_exactly_one_cell_in_odd_width_windows() {
        let mut mux = mux();
        mux.layout((213, 58));
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        let right = mux.active_id();
        for _ in 0..10 {
            let before = mux.active_rect();
            assert!(mux.adjust(right, Direction::Left, 1));
            assert_eq!(mux.active_rect().w, before.w + 1);
            assert_eq!(mux.active_rect().x, before.x - 1);
        }
    }

    #[test]
    fn tab_switch_preserves_original_identity_and_closing_active_selects_survivor() {
        let mut mux = mux();
        let first = mux.active_id();
        let second = mux.add_tab((), PathBuf::from("C:/second"), "cmd".into());
        assert_ne!(first, second);
        assert_eq!(mux.tab_count(), 2);
        assert!(mux.activate_tab(0));
        assert_eq!(mux.active_id(), first);
        assert_eq!(mux.relative_tab(-1), 1);
        assert!(mux.remove(first));
        assert_eq!(mux.active_id(), second);
        assert!(!mux.remove(second));
        assert_eq!(mux.active_id(), second);
    }

    #[test]
    fn signed_tab_indices_match_wezterm_without_wrapping_positive_overflow() {
        let mut mux = mux();
        mux.add_tab((), PathBuf::new(), "nu".into());
        mux.add_tab((), PathBuf::new(), "nu".into());
        for (requested, expected) in [
            (0, Some(0)),
            (2, Some(2)),
            (3, None),
            (-1, Some(2)),
            (-2, Some(1)),
            (-3, Some(0)),
            (-4, Some(0)),
            (isize::MIN, Some(0)),
            (isize::MAX, None),
        ] {
            assert_eq!(mux.tab_index(requested), expected, "index {requested}");
        }
        assert_eq!(mux.active_tab(), 2);
        mux.remove(mux.active_id());
        assert_eq!(mux.tab_index(-1), Some(1));
        assert_eq!(mux.relative_tab(-1), 0);
        assert_eq!(mux.relative_tab(1), 0);
    }

    #[test]
    fn nested_split_has_distinct_geometry_separator_focus_and_collapse() {
        let mut mux = mux();
        let left = mux.active_id();
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        let right = mux.active_id();
        assert_eq!(mux.visible()[0].rect.w, 40);
        assert_eq!(
            mux.active_rect(),
            PaneRect {
                x: 41,
                y: 0,
                w: 40,
                h: 25
            }
        );
        assert_eq!(mux.neighbor(Direction::Left), Some(left));
        mux.split((), PathBuf::new(), "nu".into(), Direction::Down);
        let bottom = mux.active_id();
        assert_eq!(mux.neighbor(Direction::Up), Some(right));
        assert!(mux.remove(right));
        assert_eq!(
            mux.active_rect(),
            PaneRect {
                x: 41,
                y: 0,
                w: 40,
                h: 25
            }
        );
        assert_eq!(mux.active_id(), bottom);
        mux.activate(left);
        assert_eq!(mux.neighbor(Direction::Right), Some(bottom));
    }

    #[test]
    fn resizing_one_cell_and_tiny_window_never_erases_the_tree() {
        let mut mux = mux();
        let left = mux.active_id();
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        let before = mux.visible()[0].rect.w;
        assert!(mux.adjust(left, Direction::Right, 1));
        assert_eq!(mux.visible()[0].rect.w, before + 1);
        mux.layout((2, 1));
        assert_eq!(mux.visible().len(), 2);
        assert!(mux.split_size(Direction::Down).is_none());
    }

    #[test]
    fn closing_background_tabs_drops_only_their_owned_sessions() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        struct Owned(Arc<AtomicUsize>);
        impl Drop for Owned {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut mux = Multiplexer::new(
            Owned(dropped.clone()),
            (80, 25),
            PathBuf::new(),
            "nu".into(),
        );
        let first = mux.active_id();
        let second = mux.add_tab(Owned(dropped.clone()), PathBuf::new(), "nu".into());
        assert!(mux.remove(first));
        assert_eq!(mux.active_id(), second);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert!(!mux.remove(second));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        drop(mux);
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn nested_resizes_move_the_nearest_divider_by_the_requested_cell_count() {
        let mut mux = mux();
        let left = mux.active_id();
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        mux.activate(left);
        mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
        let before = mux.visible()[0].rect.w;
        assert!(mux.adjust(left, Direction::Right, 1));
        assert_eq!(mux.visible()[0].rect.w, before + 1);
        let before = mux.visible();
        assert!(!mux.adjust(left, Direction::Left, 1));
        assert_eq!(mux.visible(), before);
    }
}
