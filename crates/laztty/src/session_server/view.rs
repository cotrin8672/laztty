use super::{Access, SessionMux, input::InputState, launch::Geometry};
use crate::session_frame::{CellEpoch, EncodedCells};
use crate::session_wire::{PaneEvent, SESSION_CHANGED_MESSAGE, ScrollAck, ShellEventFilter};
use anyhow::{Result, ensure};
use laztty_core::lock_or_recover;
use laztty_session::{PaneId, TabId};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW};

#[derive(Default)]
pub(super) struct ViewWake {
    seq: Mutex<u64>,
    changed: Condvar,
    closed: AtomicBool,
}

impl ViewWake {
    pub fn seq(&self) -> u64 {
        *lock_or_recover(&self.seq)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn notify(&self) {
        let mut seq = lock_or_recover(&self.seq);
        *seq = seq.wrapping_add(1);
        self.changed.notify_all();
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notify();
    }

    pub fn wait_timeout(&self, seen: u64, timeout: Duration) {
        let guard = lock_or_recover(&self.seq);
        if *guard != seen || self.is_closed() {
            return;
        }
        let _ = self.changed.wait_timeout(guard, timeout);
    }
}

#[derive(Clone, Copy)]
pub(super) struct Location {
    pub tab: TabId,
    pub pane: PaneId,
}

impl Location {
    pub fn current(mux: &SessionMux) -> Self {
        Self {
            tab: mux.active_tab_id().expect("live mux has an active tab"),
            pane: mux.active_id(),
        }
    }
}

#[derive(Default)]
pub(super) struct EncodedViewCells {
    pub epoch: Option<CellEpoch>,
    pub panes: BTreeMap<PaneId, EncodedCells>,
}

pub(super) type EncodedPaneCells = Arc<Mutex<EncodedViewCells>>;

pub(super) struct View {
    pub access: Access,
    pub history: super::session::history::History,
    pub location: Location,
    pub encoded_cells: EncodedPaneCells,
    pub preferred: Geometry,
    pub input: InputState,
    pub image_deadline: Option<Instant>,
    pub scroll_ack: Option<ScrollAck>,
    pub shell_event_filter: ShellEventFilter,
    pub shell_events: Vec<PaneEvent>,
    pub window: Option<UpdateWindow>,
    pub wake: Arc<ViewWake>,
    pub revision: u64,
    pub tab_summary_digest: u64,
    chosen: BTreeMap<TabId, PaneId>,
}

impl View {
    pub fn new(location: Location, preferred: Geometry, access: Access) -> Self {
        Self {
            access,
            location,
            encoded_cells: EncodedPaneCells::default(),
            preferred,
            input: InputState::default(),
            history: Default::default(),
            image_deadline: None,
            scroll_ack: None,
            shell_event_filter: ShellEventFilter::default(),
            shell_events: Vec::new(),
            window: None,
            wake: Arc::new(ViewWake::default()),
            revision: 1,
            tab_summary_digest: 0,
            chosen: BTreeMap::from([(location.tab, location.pane)]),
        }
    }

    pub fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.wake.notify();
    }

    pub fn select(&mut self, location: Location) {
        self.location = location;
        self.chosen.insert(location.tab, location.pane);
    }

    pub fn pane_for(&self, mux: &SessionMux, index: usize, tab: TabId) -> PaneId {
        self.chosen
            .get(&tab)
            .copied()
            .or_else(|| mux.tab_active_pane(tab))
            .unwrap_or_else(|| mux.visible_in(index)[0].id)
    }

    pub fn repair(&mut self, mux: &SessionMux, previous_tabs: &[TabId]) {
        self.chosen.retain(|_, pane| mux.session(*pane).is_some());
        self.input.prune(mux);
        if mux.session(self.location.pane).is_none() {
            let index = fallback_index(mux, self.location, previous_tabs);
            let tab = mux.tab_at(index).expect("live mux has a surviving tab");
            let pane = self.pane_for(mux, index, tab);
            self.select(Location { tab, pane });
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
        // SAFETY: `GetWindowThreadProcessId` safely validates the HWND and writes the owner PID into `pid`.
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd as _, &mut pid) };
        thread != 0 && pid == self.owner
    }

    pub fn notify(&mut self) {
        if !self.pending && self.belongs_to_peer() {
            // SAFETY: `self.hwnd` was verified to belong to `self.owner` and the message carries no pointers.
            self.pending =
                unsafe { PostMessageW(self.hwnd as _, SESSION_CHANGED_MESSAGE, 0, 0) } != 0;
        }
    }
}

pub(super) fn fallback_index(
    mux: &SessionMux,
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

pub(super) fn tab_order(mux: &SessionMux) -> Vec<TabId> {
    (0..mux.tab_count())
        .filter_map(|index| mux.tab_at(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_wake_recovers_from_poisoned_seq_mutex() {
        let wake = Arc::new(ViewWake::default());
        let poisoned = Arc::clone(&wake);
        let handle = std::thread::spawn(move || {
            let mut seq = poisoned.seq.lock().unwrap();
            *seq = 7;
            panic!("intentional view wake poison");
        });
        assert!(handle.join().is_err());
        assert!(wake.seq.is_poisoned());
        assert_eq!(wake.seq(), 7);
        wake.notify();
        assert_eq!(wake.seq(), 8);
        wake.wait_timeout(7, Duration::from_millis(10));
    }
}
