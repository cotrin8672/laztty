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
    size: (u16, u16),
}

impl Model {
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
            let tab = &mut self.tabs[index];
            tab.panes.retain(|&id| id != pane);
            if tab.panes.is_empty() {
                let removed = self.tabs.remove(index);
                if self.focused == Some(removed.id) {
                    self.focused = self.tabs.get(index).or(self.tabs.last()).map(|tab| tab.id);
                }
            } else if tab.focused == pane {
                tab.focused = tab.panes[0];
            }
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
                let rect = mux.active_rect();
                let room = match direction {
                    Direction::Left | Direction::Right => rect.w >= 5,
                    Direction::Above | Direction::Below => rect.h >= 3,
                };
                let predicted = mux.split_size(direction);
                prop_assert_eq!(predicted.is_some(), room);
                if let Some(predicted) = predicted {
                    let index = tab.panes.iter().position(|&id| id == tab.focused).unwrap();
                    mux.split(token, PathBuf::new(), "shell".into(), direction);
                    let pane = mux.active_id();
                    prop_assert!(self.issued_panes.insert(pane, token).is_none());
                    let after = matches!(direction, Direction::Right | Direction::Below);
                    tab.panes.insert(index + usize::from(after), pane);
                    tab.focused = pane;
                    let actual = mux.active_rect();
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
                if self.focused.is_some() {
                    let before = mux.visible();
                    if !mux.adjust_active_split(direction, cells) {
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
            if owner.is_none() || owner != self.focused {
                prop_assert_eq!(mux.visible_rect(id), None);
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
            prop_assert_eq!(mux.visible_rect(pane.id), Some(rect));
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
}
