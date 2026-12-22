use crate::mux::{Direction, EndOutcome, EndReason, Multiplexer, PaneId, TabId};
use proptest::{prelude::*, test_runner::TestCaseResult};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Clone, Debug)]
enum Operation {
    AddTab,
    AddBackgroundTab,
    Split(Direction),
    SplitPane(usize, Direction),
    ActivatePane(usize),
    ActivateTab(usize),
    ClosePane(usize),
    CloseTab(usize),
    Reap(u8),
    Resize(u16, u16),
    Adjust(Direction, i32),
}

fn direction() -> impl Strategy<Value = Direction> {
    prop_oneof![
        Just(Direction::Left),
        Just(Direction::Right),
        Just(Direction::Above),
        Just(Direction::Below),
    ]
}

fn operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        2 => Just(Operation::AddTab),
        2 => Just(Operation::AddBackgroundTab),
        2 => direction().prop_map(Operation::Split),
        2 => (0..64usize, direction()).prop_map(|(selector, dir)| Operation::SplitPane(selector, dir)),
        1 => (0..64usize).prop_map(Operation::ActivatePane),
        1 => (0..64usize).prop_map(Operation::ActivateTab),
        1 => (0..64usize).prop_map(Operation::ClosePane),
        1 => (0..64usize).prop_map(Operation::CloseTab),
        1 => any::<u8>().prop_map(Operation::Reap),
        1 => (1..6u16, 1..4u16).prop_map(|(cols, rows)| Operation::Resize(cols, rows)),
        1 => (20..180u16, 10..60u16).prop_map(|(cols, rows)| Operation::Resize(cols, rows)),
        1 => (direction(), 1..6i32).prop_map(|(direction, cells)| Operation::Adjust(direction, cells)),
    ]
}

struct ModelTab {
    id: TabId,
    panes: Vec<PaneId>,
    focused: PaneId,
}

/// Track ownership, traversal order, and focus. Check geometry against
/// viewport bounds and neighboring rectangles.
#[derive(Default)]
struct Model {
    tabs: Vec<ModelTab>,
    focused: Option<TabId>,
    issued_panes: BTreeMap<PaneId, usize>,
    issued_tabs: BTreeSet<TabId>,
    focused_at: BTreeMap<PaneId, u64>,
    focus_seq: u64,
    size: (u16, u16),
}

impl Model {
    fn record_focus(&mut self, pane: PaneId) {
        self.focus_seq = self.focus_seq.wrapping_add(1);
        self.focused_at.insert(pane, self.focus_seq);
    }

    fn fallback_pane(&self, panes: &[PaneId]) -> PaneId {
        let mut best = panes[0];
        let mut best_focus = self.focused_at.get(&best).copied().unwrap_or(0);
        for &pane in panes.iter().skip(1) {
            let focus = self.focused_at.get(&pane).copied().unwrap_or(0);
            if focus > best_focus {
                best = pane;
                best_focus = focus;
            }
        }
        best
    }

    fn add_tab(&mut self, id: TabId, pane: PaneId, token: usize) -> TestCaseResult {
        prop_assert!(self.issued_tabs.insert(id), "reused tab {:?}", id);
        prop_assert!(
            self.issued_panes.insert(pane, token).is_none(),
            "reused pane {}",
            pane
        );
        self.tabs.push(ModelTab {
            id,
            panes: vec![pane],
            focused: pane,
        });
        self.focused = Some(id);
        self.record_focus(pane);
        Ok(())
    }

    fn owner_index(&self, pane: PaneId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.panes.contains(&pane))
    }

    fn pane_for_selector(&self, selector: usize) -> PaneId {
        *self
            .issued_panes
            .keys()
            .nth(selector % self.issued_panes.len())
            .unwrap()
    }

    fn close(
        &mut self,
        panes: Vec<PaneId>,
        reason: EndReason,
        outcome: EndOutcome<usize>,
    ) -> TestCaseResult {
        for &pane in &panes {
            let index = self.owner_index(pane).unwrap();
            let new_active = {
                self.tabs[index].panes.retain(|&id| id != pane);
                if self.tabs[index].panes.is_empty() {
                    let removed = self.tabs.remove(index);
                    if self.focused == Some(removed.id) {
                        self.focused = self.tabs.get(index).or(self.tabs.last()).map(|tab| tab.id);
                    }
                    None
                } else if self.tabs[index].focused == pane {
                    let next = self.fallback_pane(&self.tabs[index].panes);
                    self.tabs[index].focused = next;
                    Some(next)
                } else {
                    None
                }
            };
            if let Some(next) = new_active {
                self.record_focus(next);
            }
            self.focused_at.remove(&pane);
        }
        prop_assert_eq!(outcome.panes(), panes.as_slice());
        prop_assert_eq!(outcome.reason(), reason);
        let last = if self.tabs.is_empty() {
            panes.last().copied()
        } else {
            None
        };
        prop_assert_eq!(outcome.last_pane(), last);
        Ok(())
    }

    fn apply(
        &mut self,
        mux: &mut Multiplexer<usize>,
        operation: Operation,
        token: usize,
    ) -> TestCaseResult {
        match operation {
            Operation::AddTab => {
                let pane = mux.add_tab(token, PathBuf::new(), "shell".into());
                self.add_tab(mux.active_tab_id().unwrap(), pane, token)?;
            }
            Operation::AddBackgroundTab => {
                let res = mux.reserve_pane();
                let pane = mux
                    .place_pane_at(res, token, PathBuf::new(), "shell".into(), None)
                    .unwrap();
                let tab_id = mux.tab_for_pane(pane).unwrap();
                prop_assert!(self.issued_tabs.insert(tab_id), "reused tab {:?}", tab_id);
                prop_assert!(
                    self.issued_panes.insert(pane, token).is_none(),
                    "reused pane {}",
                    pane
                );
                self.tabs.push(ModelTab {
                    id: tab_id,
                    panes: vec![pane],
                    focused: pane,
                });
                if self.focused.is_none() {
                    self.focused = Some(tab_id);
                }
            }
            Operation::Split(direction) => {
                let Some(tab) = self
                    .tabs
                    .iter_mut()
                    .find(|tab| Some(tab.id) == self.focused)
                else {
                    return Ok(());
                };
                let rect = mux.pane_rect(tab.focused).unwrap();
                let room = match direction {
                    Direction::Left | Direction::Right => rect.w >= 5,
                    Direction::Above | Direction::Below => rect.h >= 3,
                };
                let predicted = mux.split_size_for(tab.focused, direction);
                prop_assert_eq!(predicted.is_some(), room);
                if let Some(predicted) = predicted {
                    let index = tab.panes.iter().position(|&id| id == tab.focused).unwrap();
                    mux.split(token, PathBuf::new(), "shell".into(), direction);
                    let pane = mux.active_id();
                    prop_assert!(self.issued_panes.insert(pane, token).is_none());
                    let after = matches!(direction, Direction::Right | Direction::Below);
                    tab.panes.insert(index + usize::from(after), pane);
                    tab.focused = pane;
                    self.record_focus(pane);
                    let actual = mux.pane_rect(pane).unwrap();
                    prop_assert_eq!(predicted, (actual.w.max(2), actual.h.max(1)));
                }
            }
            Operation::SplitPane(selector, direction) => {
                let target = self.pane_for_selector(selector);
                let Some(tab_index) = self.owner_index(target) else {
                    prop_assert_eq!(mux.split_size_for(target, direction), None);
                    prop_assert_eq!(
                        mux.split_pane(target, token, PathBuf::new(), "shell".into(), direction),
                        None
                    );
                    return Ok(());
                };
                let rect = mux.pane_rect(target).unwrap();
                let room = match direction {
                    Direction::Left | Direction::Right => rect.w >= 5,
                    Direction::Above | Direction::Below => rect.h >= 3,
                };
                let predicted = mux.split_size_for(target, direction);
                prop_assert_eq!(predicted.is_some(), room);
                if let Some(predicted) = predicted {
                    let tab = &mut self.tabs[tab_index];
                    let index = tab.panes.iter().position(|&id| id == target).unwrap();
                    let pane = mux
                        .split_pane(target, token, PathBuf::new(), "shell".into(), direction)
                        .unwrap();
                    prop_assert!(self.issued_panes.insert(pane, token).is_none());
                    let after = matches!(direction, Direction::Right | Direction::Below);
                    tab.panes.insert(index + usize::from(after), pane);
                    let actual = mux.pane_rect(pane).unwrap();
                    prop_assert_eq!(predicted, (actual.w.max(2), actual.h.max(1)));
                }
            }
            Operation::ActivatePane(selector) => {
                let pane = self.pane_for_selector(selector);
                let mut changed = false;
                if let Some(index) = self.owner_index(pane) {
                    let tab = &mut self.tabs[index];
                    changed = self.focused != Some(tab.id) || tab.focused != pane;
                    self.focused = Some(tab.id);
                    tab.focused = pane;
                    self.record_focus(pane);
                }
                prop_assert_eq!(mux.activate(pane), changed);
            }
            Operation::ActivateTab(selector) => {
                let index = selector % (self.tabs.len() + 1);
                let mut changed = false;
                if let Some(tab) = self.tabs.get(index) {
                    changed = self.focused != Some(tab.id);
                    self.focused = Some(tab.id);
                }
                prop_assert_eq!(mux.activate_tab(index), changed);
            }
            Operation::ClosePane(selector) => {
                let pane = self.pane_for_selector(selector);
                let removed = self.owner_index(pane).map(|_| pane).into_iter().collect();
                self.close(removed, EndReason::ClosePane, mux.close_pane(pane))?;
            }
            Operation::CloseTab(selector) => {
                let index = selector % self.issued_tabs.len();
                let tab = *self.issued_tabs.iter().nth(index).unwrap();
                let removed = self
                    .tabs
                    .iter()
                    .find(|model| model.id == tab)
                    .map(|model| model.panes.clone())
                    .unwrap_or_default();
                self.close(removed, EndReason::CloseTab, mux.close_tab(tab))?;
            }
            Operation::Reap(mask) => {
                let exited = |token: &usize| mask & (1 << (token % 8)) != 0;
                let removed = self
                    .issued_panes
                    .iter()
                    .filter_map(|(&pane, token)| {
                        (self.owner_index(pane).is_some() && exited(token)).then_some(pane)
                    })
                    .collect();
                self.close(removed, EndReason::ChildExited, mux.reap_where(exited))?;
            }
            Operation::Resize(cols, rows) => {
                self.size = (cols, rows);
                mux.layout(self.size);
            }
            Operation::Adjust(direction, cells) => {
                if let Some(tab) = self.tabs.iter().find(|tab| Some(tab.id) == self.focused) {
                    let before = mux.visible();
                    if !mux.adjust_split(tab.focused, direction, cells) {
                        prop_assert_eq!(mux.visible(), before);
                    }
                }
            }
        }
        Ok(())
    }

    fn check(&self, mux: &Multiplexer<usize>) -> TestCaseResult {
        prop_assert_eq!(mux.tab_count(), self.tabs.len());
        prop_assert_eq!(
            mux.pane_count(),
            self.tabs.iter().map(|tab| tab.panes.len()).sum::<usize>()
        );
        prop_assert_eq!(mux.active_tab_id(), self.focused);
        for &id in &self.issued_tabs {
            prop_assert_eq!(
                mux.tab_index_of(id),
                self.tabs.iter().position(|tab| tab.id == id)
            );
        }
        for (index, tab) in self.tabs.iter().enumerate() {
            prop_assert_eq!(mux.tab_at(index), Some(tab.id));
            prop_assert_eq!(mux.tab_active_pane(tab.id), Some(tab.focused));
        }
        for (&id, token) in &self.issued_panes {
            let owner = self.owner_index(id).map(|index| self.tabs[index].id);
            prop_assert_eq!(mux.tab_for_pane(id), owner);
            prop_assert_eq!(mux.session(id), owner.map(|_| token));
            if let Some(tab) = owner {
                prop_assert_eq!(mux.visible_rect_in(tab, id), mux.pane_rect(id));
            }
            if let Some(tab) = self.focused.filter(|tab| Some(*tab) != owner) {
                prop_assert_eq!(mux.visible_rect_in(tab, id), None);
            }
        }

        let visible = mux.visible();
        for (index, _tab) in self.tabs.iter().enumerate() {
            let expected = crate::mux::layout::placements(&mux.tabs[index].layout, self.size);
            prop_assert_eq!(mux.visible_in(index), expected);
        }
        if let Some((index, tab)) = self
            .tabs
            .iter()
            .enumerate()
            .find(|(_, tab)| Some(tab.id) == self.focused)
        {
            prop_assert_eq!(mux.active_tab(), index);
            prop_assert_eq!(mux.active_id(), tab.focused);
            let visible_ids: Vec<_> = visible.iter().map(|pane| pane.id).collect();
            prop_assert_eq!(visible_ids.as_slice(), tab.panes.as_slice());
        } else {
            prop_assert!(visible.is_empty());
        }
        let (cols, rows) = self.size;
        for (index, pane) in visible.iter().enumerate() {
            let rect = pane.rect;
            prop_assert_eq!(
                mux.visible_rect_in(self.focused.unwrap(), pane.id),
                Some(rect)
            );
            prop_assert!(rect.right() <= u32::from(cols));
            prop_assert!(rect.bottom() <= u32::from(rows));
            for other in &visible[..index] {
                let other = other.rect;
                let overlaps = u32::from(rect.x.max(other.x)) < rect.right().min(other.right())
                    && u32::from(rect.y.max(other.y)) < rect.bottom().min(other.bottom());
                prop_assert!(!overlaps, "overlapping panes {:?} and {:?}", rect, other);
            }
        }
        Ok(())
    }
}

proptest! {
    #[test]
    fn generated_pane_and_tab_operations_match_the_ownership_model(
        operations in proptest::collection::vec(operation(), 1..64),
    ) {
        let size = (81, 25);
        let mut mux = Multiplexer::new(0, size, PathBuf::new(), "shell".into());
        let mut model = Model { size, ..Model::default() };
        model.add_tab(mux.active_tab_id().unwrap(), mux.active_id(), 0)?;
        model.check(&mux)?;
        for (index, operation) in operations.into_iter().enumerate() {
            model.apply(&mut mux, operation, index + 1)?;
            model.check(&mux)?;
        }
    }

    #[test]
    fn multi_view_interleaved_operations_isolate_views_and_preserve_tab_active_pane(
        operations in proptest::collection::vec(view_operation(), 1..64),
    ) {
        let size = (96, 32);
        let mut mux = Multiplexer::new(0, size, PathBuf::new(), "shell".into());
        let initial_tab = mux.active_tab_id().unwrap();
        let initial_pane = mux.active_id();
        let mut views = [
            SimView::new(initial_tab, initial_pane),
            SimView::new(initial_tab, initial_pane),
            SimView::new(initial_tab, initial_pane),
        ];
        let mut tab_active: BTreeMap<TabId, PaneId> = BTreeMap::from([(initial_tab, initial_pane)]);
        let mut tab_panes: BTreeMap<TabId, Vec<PaneId>> =
            BTreeMap::from([(initial_tab, vec![initial_pane])]);
        let mut focused_at: BTreeMap<PaneId, u64> = BTreeMap::from([(initial_pane, 1)]);
        let mut focus_seq = 1u64;
        let mut issued_panes = vec![initial_pane];

        for (step, op) in operations.into_iter().enumerate() {
            if mux.tab_count() == 0 {
                break;
            }
            let token = step + 1;
            let active_tab_before = mux.active_tab_id();
            let views_before: Vec<(TabId, PaneId)> =
                views.iter().map(|v| (v.tab, v.pane)).collect();

            match op {
                ViewOp::NewTab(vi) => {
                    let res = mux.reserve_pane();
                    let pane = mux
                        .place_pane_at(res, token, PathBuf::new(), "shell".into(), None)
                        .unwrap();
                    let tab = mux.tab_for_pane(pane).unwrap();
                    mux.set_tab_active(pane);
                    focus_seq = focus_seq.wrapping_add(1);
                    focused_at.insert(pane, focus_seq);
                    issued_panes.push(pane);
                    tab_active.insert(tab, pane);
                    tab_panes.insert(tab, vec![pane]);
                    views[vi].select(tab, pane);
                    // Global active_tab and other views must not change.
                    prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                    for (other, &(bt, bp)) in views_before.iter().enumerate() {
                        if other != vi {
                            prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                        }
                    }
                }
                ViewOp::Split(vi, dir) => {
                    let target = views[vi].pane;
                    let target_tab = views[vi].tab;
                    if mux.split_size_for(target, dir).is_some() {
                        let pane = mux
                            .split_pane(target, token, PathBuf::new(), "shell".into(), dir)
                            .unwrap();
                        mux.set_tab_active(pane);
                        focus_seq = focus_seq.wrapping_add(1);
                        focused_at.insert(pane, focus_seq);
                        issued_panes.push(pane);
                        let list = tab_panes.get_mut(&target_tab).unwrap();
                        let pos = list.iter().position(|&p| p == target).unwrap();
                        let after = matches!(dir, Direction::Right | Direction::Below);
                        list.insert(pos + usize::from(after), pane);
                        tab_active.insert(target_tab, pane);
                        views[vi].select(target_tab, pane);
                        prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                        for (other, &(bt, bp)) in views_before.iter().enumerate() {
                            if other != vi {
                                prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                            }
                        }
                    }
                }
                ViewOp::ControlSplit(selector, dir) => {
                    let target = issued_panes[selector % issued_panes.len()];
                    if let Some(target_tab) = mux.tab_for_pane(target)
                        && mux.split_size_for(target, dir).is_some()
                    {
                        let active_before_in_tab = mux.tab_active_pane(target_tab);
                        let pane = mux
                            .split_pane(target, token, PathBuf::new(), "shell".into(), dir)
                            .unwrap();
                        mux.record_focus(pane);
                        focus_seq = focus_seq.wrapping_add(1);
                        focused_at.insert(pane, focus_seq);
                        issued_panes.push(pane);
                        let list = tab_panes.get_mut(&target_tab).unwrap();
                        let pos = list.iter().position(|&p| p == target).unwrap();
                        let after = matches!(dir, Direction::Right | Direction::Below);
                        list.insert(pos + usize::from(after), pane);
                        // Control split must not clobber global active_tab, tab.active, or any view.
                        prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                        prop_assert_eq!(mux.tab_active_pane(target_tab), active_before_in_tab);
                        for (other, &(bt, bp)) in views_before.iter().enumerate() {
                            prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                        }
                    }
                }
                ViewOp::FocusPane(vi, selector) => {
                    let target = issued_panes[selector % issued_panes.len()];
                    if let Some(tab) = mux.tab_for_pane(target) {
                        mux.set_tab_active(target);
                        focus_seq = focus_seq.wrapping_add(1);
                        focused_at.insert(target, focus_seq);
                        tab_active.insert(tab, target);
                        views[vi].select(tab, target);
                        prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                        for (other, &(bt, bp)) in views_before.iter().enumerate() {
                            if other != vi {
                                prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                            }
                        }
                    }
                }
                ViewOp::FocusNeighbor(vi, dir) => {
                    let source = views[vi].pane;
                    let source_tab = views[vi].tab;
                    if let Some(next) = mux.neighbor_of(source, dir) {
                        prop_assert_eq!(mux.tab_for_pane(next), Some(source_tab));
                        mux.set_tab_active(next);
                        focus_seq = focus_seq.wrapping_add(1);
                        focused_at.insert(next, focus_seq);
                        tab_active.insert(source_tab, next);
                        views[vi].select(source_tab, next);
                    }
                    prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                    for (other, &(bt, bp)) in views_before.iter().enumerate() {
                        if other != vi {
                            prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                        }
                    }
                }
                ViewOp::RelativeTab(vi, delta) => {
                    let idx = mux.relative_tab_of(views[vi].tab, delta).unwrap();
                    let tab = mux.tab_at(idx).unwrap();
                    let pane = views[vi].pane_for(&mux, idx, tab);
                    mux.set_tab_active(pane);
                    focus_seq = focus_seq.wrapping_add(1);
                    focused_at.insert(pane, focus_seq);
                    tab_active.insert(tab, pane);
                    views[vi].select(tab, pane);
                    prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                    for (other, &(bt, bp)) in views_before.iter().enumerate() {
                        if other != vi {
                            prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                        }
                    }
                }
                ViewOp::AdjustSplit(vi, dir, cells) => {
                    let _ = mux.adjust_split(views[vi].pane, dir, cells);
                    prop_assert_eq!(mux.active_tab_id(), active_tab_before);
                    for (other, &(bt, bp)) in views_before.iter().enumerate() {
                        prop_assert_eq!((views[other].tab, views[other].pane), (bt, bp));
                    }
                }
                ViewOp::ClosePane(selector) => {
                    let target = issued_panes[selector % issued_panes.len()];
                    let prev_tabs: Vec<TabId> = (0..mux.tab_count())
                        .filter_map(|i| mux.tab_at(i))
                        .collect();
                    let outcome = mux.close_pane(target);
                    if !outcome.panes().is_empty() {
                        let tab = tab_panes
                            .iter()
                            .find_map(|(&t, ps)| ps.contains(&target).then_some(t))
                            .unwrap();
                        let list = tab_panes.get_mut(&tab).unwrap();
                        list.retain(|&p| p != target);
                        if list.is_empty() {
                            tab_panes.remove(&tab);
                            tab_active.remove(&tab);
                        } else if tab_active[&tab] == target {
                            let mut best = list[0];
                            let mut best_focus = focused_at.get(&best).copied().unwrap_or(0);
                            for &p in list.iter().skip(1) {
                                let f = focused_at.get(&p).copied().unwrap_or(0);
                                if f > best_focus {
                                    best = p;
                                    best_focus = f;
                                }
                            }
                            tab_active.insert(tab, best);
                            focus_seq = focus_seq.wrapping_add(1);
                            focused_at.insert(best, focus_seq);
                        }
                        focused_at.remove(&target);
                        if mux.tab_count() > 0 {
                            for view in &mut views {
                                view.repair(&mux, &prev_tabs);
                            }
                        }
                    }
                }
            }

            if mux.tab_count() == 0 {
                break;
            }
            // Verify every tab's active pane matches the MRU model and every view is valid.
            for (&tab, &expected_pane) in &tab_active {
                prop_assert_eq!(mux.tab_active_pane(tab), Some(expected_pane));
            }
            for view in &views {
                prop_assert!(mux.session(view.pane).is_some());
                prop_assert_eq!(mux.tab_for_pane(view.pane), Some(view.tab));
                prop_assert_eq!(
                    mux.visible_rect_in(view.tab, view.pane),
                    mux.pane_rect(view.pane)
                );
            }
        }
    }
}

#[derive(Clone, Debug)]
enum ViewOp {
    NewTab(usize),
    Split(usize, Direction),
    ControlSplit(usize, Direction),
    FocusPane(usize, usize),
    FocusNeighbor(usize, Direction),
    RelativeTab(usize, i32),
    AdjustSplit(usize, Direction, i32),
    ClosePane(usize),
}

fn view_operation() -> impl Strategy<Value = ViewOp> {
    prop_oneof![
        2 => (0..3usize).prop_map(ViewOp::NewTab),
        3 => (0..3usize, direction()).prop_map(|(v, d)| ViewOp::Split(v, d)),
        2 => (0..64usize, direction()).prop_map(|(p, d)| ViewOp::ControlSplit(p, d)),
        2 => (0..3usize, 0..64usize).prop_map(|(v, p)| ViewOp::FocusPane(v, p)),
        2 => (0..3usize, direction()).prop_map(|(v, d)| ViewOp::FocusNeighbor(v, d)),
        2 => (0..3usize, -2..=2i32).prop_map(|(v, d)| ViewOp::RelativeTab(v, d)),
        1 => (0..3usize, direction(), 1..4i32).prop_map(|(v, d, c)| ViewOp::AdjustSplit(v, d, c)),
        1 => (0..64usize).prop_map(ViewOp::ClosePane),
    ]
}

struct SimView {
    tab: TabId,
    pane: PaneId,
    chosen: BTreeMap<TabId, PaneId>,
}

impl SimView {
    fn new(tab: TabId, pane: PaneId) -> Self {
        Self {
            tab,
            pane,
            chosen: BTreeMap::from([(tab, pane)]),
        }
    }

    fn select(&mut self, tab: TabId, pane: PaneId) {
        self.tab = tab;
        self.pane = pane;
        self.chosen.insert(tab, pane);
    }

    fn pane_for(&self, mux: &Multiplexer<usize>, index: usize, tab: TabId) -> PaneId {
        self.chosen
            .get(&tab)
            .copied()
            .or_else(|| mux.tab_active_pane(tab))
            .unwrap_or_else(|| mux.visible_in(index)[0].id)
    }

    fn repair(&mut self, mux: &Multiplexer<usize>, previous_tabs: &[TabId]) {
        self.chosen.retain(|_, pane| mux.session(*pane).is_some());
        if mux.session(self.pane).is_none() {
            let index = mux.tab_index_of(self.tab).unwrap_or_else(|| {
                previous_tabs
                    .iter()
                    .position(|&tab| tab == self.tab)
                    .unwrap_or(0)
                    .min(mux.tab_count() - 1)
            });
            let tab = mux.tab_at(index).unwrap();
            let pane = self.pane_for(mux, index, tab);
            self.select(tab, pane);
        }
    }
}
