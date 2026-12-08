use super::{input::InputState, launch::Geometry};
use laztty_session::{Multiplexer, PaneId, TabId};
use std::{collections::BTreeMap, time::Instant};

#[derive(Clone, Copy)]
pub(super) struct Location {
    pub tab: TabId,
    pub pane: PaneId,
}

impl Location {
    pub fn current(mux: &Multiplexer) -> Self {
        Self {
            tab: mux.active_tab_id().expect("live mux has an active tab"),
            pane: mux.active_id(),
        }
    }
}

pub(super) struct View {
    pub location: Location,
    pub preferred: Geometry,
    pub input: InputState,
    pub image_deadline: Option<Instant>,
    chosen: BTreeMap<TabId, PaneId>,
}

impl View {
    pub fn new(location: Location, preferred: Geometry) -> Self {
        Self {
            location,
            preferred,
            input: InputState::default(),
            image_deadline: None,
            chosen: BTreeMap::from([(location.tab, location.pane)]),
        }
    }

    pub fn select(&mut self, mux: &Multiplexer) {
        self.location = Location::current(mux);
        self.chosen.insert(self.location.tab, self.location.pane);
    }

    pub fn choose_tab(&self, mux: &mut Multiplexer, index: usize) {
        mux.activate_tab(index);
        let tab = mux.active_tab_id().expect("live mux has an active tab");
        let pane = self
            .chosen
            .get(&tab)
            .copied()
            .filter(|&pane| mux.visible_rect(pane).is_some())
            .unwrap_or_else(|| mux.visible()[0].id);
        mux.activate(pane);
    }

    pub fn restore_tab_choices(&self, mux: &mut Multiplexer) {
        for index in 0..mux.tab_count() {
            mux.activate_tab(index);
            let tab = mux.active_tab_id().unwrap();
            let pane = self
                .chosen
                .get(&tab)
                .copied()
                .unwrap_or_else(|| mux.visible()[0].id);
            mux.activate(pane);
        }
        mux.activate(self.location.pane);
    }

    pub fn repair(&mut self, mux: &mut Multiplexer, previous_tabs: &[TabId]) {
        self.chosen.retain(|_, pane| mux.session(*pane).is_some());
        self.input.prune(mux);
        if mux.session(self.location.pane).is_none() {
            let index = fallback_index(mux, self.location, previous_tabs);
            self.choose_tab(mux, index);
            self.select(mux);
        }
    }
}

pub(super) fn fallback_index(
    mux: &Multiplexer,
    location: Location,
    previous_tabs: &[TabId],
) -> usize {
    mux.tab_index_of(location.tab).unwrap_or_else(|| {
        previous_tabs
            .iter()
            .position(|&tab| tab == location.tab)
            .unwrap_or(0)
            .min(mux.tab_count() - 1)
    })
}

pub(super) fn tab_order(mux: &Multiplexer) -> Vec<TabId> {
    (0..mux.tab_count())
        .filter_map(|index| mux.tab_at(index))
        .collect()
}
