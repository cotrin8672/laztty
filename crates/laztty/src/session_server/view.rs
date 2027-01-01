use super::{SessionMux, input::InputState, launch::Geometry};
use crate::lock_or_recover;
use crate::session_frame::{CellEpoch, EncodedCells};
use crate::session_wire::{PaneEvent, SESSION_CHANGED_MESSAGE, ScrollAck, ShellEventFilter};
use anyhow::{Result, ensure};
use laztty_session::{PaneId, TabId};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW};

mod wake;
use std::sync as wake_sync;
pub(super) use wake::ViewWake;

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
    pub remote: Option<super::RemoteView>,
    pub host_desktop: bool,
    pub focus_epoch: Option<u64>,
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
    pub actions: super::session::ViewActions,
    pub wake: Arc<ViewWake>,
    pub revision: u64,
    pub tab_summary_digest: u64,
    chosen: BTreeMap<TabId, PaneId>,
}

impl View {
    pub fn new(location: Location, preferred: Geometry, host_desktop: bool) -> Self {
        Self {
            remote: None,
            host_desktop,
            focus_epoch: None,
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
            actions: Default::default(),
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

    pub(super) fn belongs_to_peer(&self) -> bool {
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

pub(super) fn notification_recipient(views: &BTreeMap<u64, View>, pane: PaneId) -> Option<u64> {
    // Deliver once even if the pane is in a background tab. Subscription
    // excludes command-only connections, on both local and SSH sessions.
    views
        .iter()
        .filter(|(_, view)| view.shell_event_filter.desktop_notifications)
        .max_by_key(|(id, view)| {
            (
                view.location.pane == pane,
                view.focus_epoch,
                std::cmp::Reverse(**id),
            )
        })
        .map(|(&id, _)| id)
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
    use std::time::Duration;

    #[test]
    fn desktop_notification_selects_one_gui_even_without_focus_or_a_visible_pane() {
        let make = |pane, desktop_notifications, focus_epoch, host_desktop| {
            let mut view = View::new(
                Location {
                    tab: serde_json::from_str("1").unwrap(),
                    pane,
                },
                Geometry::new((80, 24), (8, 16)).unwrap(),
                host_desktop,
            );
            view.shell_event_filter.desktop_notifications = desktop_notifications;
            view.focus_epoch = focus_epoch;
            view
        };
        let mut views = BTreeMap::from([(1, make(5, false, Some(99), true))]);
        assert_eq!(notification_recipient(&views, 5), None);
        views.insert(2, make(5, true, None, false)); // SSH, background
        views.insert(3, make(8, true, Some(7), true));
        assert_eq!(notification_recipient(&views, 5), Some(2));
        assert_eq!(notification_recipient(&views, 90), Some(3));
        views.get_mut(&3).unwrap().focus_epoch = None;
        assert_eq!(notification_recipient(&views, 90), Some(2));
    }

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
