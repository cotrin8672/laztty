use super::{input::InputState, launch::Geometry};
use crate::session_frame::EncodedCells;
use crate::session_wire::{PaneEvent, SESSION_CHANGED_MESSAGE, ScrollAck, ShellEventFilter};
use anyhow::{Result, ensure};
use laztty_session::{Multiplexer, PaneId, TabId};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW};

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

pub(super) type EncodedPaneCells = Arc<Mutex<BTreeMap<PaneId, EncodedCells>>>;

pub(super) struct View {
    pub location: Location,
    pub encoded_cells: EncodedPaneCells,
    pub preferred: Geometry,
    pub input: InputState,
    pub image_deadline: Option<Instant>,
    pub scroll_ack: Option<ScrollAck>,
    pub shell_event_filter: ShellEventFilter,
    pub shell_events: Vec<PaneEvent>,
    pub window: Option<UpdateWindow>,
    pub revision: u64,
    chosen: BTreeMap<TabId, PaneId>,
}

impl View {
    pub fn new(location: Location, preferred: Geometry) -> Self {
        Self {
            location,
            encoded_cells: EncodedPaneCells::default(),
            preferred,
            input: InputState::default(),
            image_deadline: None,
            scroll_ack: None,
            shell_event_filter: ShellEventFilter::default(),
            shell_events: Vec::new(),
            window: None,
            revision: 1,
            chosen: BTreeMap::from([(location.tab, location.pane)]),
        }
    }

    pub fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn select(&mut self, mux: &Multiplexer) {
        self.location = Location::current(mux);
        self.chosen.insert(self.location.tab, self.location.pane);
    }

    pub fn choose_tab(&self, mux: &mut Multiplexer, index: usize) {
        mux.activate_tab(index);
        let tab = mux.active_tab_id().expect("live mux has an active tab");
        let pane = self.pane_for(mux, mux.active_tab(), tab);
        mux.activate(pane);
    }

    pub fn pane_for(&self, mux: &Multiplexer, index: usize, tab: TabId) -> PaneId {
        self.chosen
            .get(&tab)
            .copied()
            .unwrap_or_else(|| mux.visible_in(index)[0].id)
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

pub(super) struct UpdateWindow {
    hwnd: usize,
    owner: u32,
    pub pending: bool,
}

impl UpdateWindow {
    pub fn new(hwnd: u64, owner: u32) -> Result<Self> {
        let window = Self {
            hwnd: usize::try_from(hwnd)?,
            owner,
            pending: false,
        };
        ensure!(
            window.belongs_to_peer(),
            "update window does not belong to the session client"
        );
        Ok(window)
    }

    fn belongs_to_peer(&self) -> bool {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd as _, &mut pid) };
        thread != 0 && pid == self.owner
    }

    pub fn notify(&mut self) {
        if !self.pending && self.belongs_to_peer() {
            self.pending =
                unsafe { PostMessageW(self.hwnd as _, SESSION_CHANGED_MESSAGE, 0, 0) } != 0;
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
