//! Native Windows drag and drop for panes that speak the kitty protocol.
//! Pane events arrive on terminal or session threads. Data for an active
//! transfer bypasses the UI thread, which may be inside a modal drag loop.
use laztty_core::lock_or_recover;
pub(crate) mod incoming;
pub(crate) mod medium;
pub(crate) mod outgoing;
#[cfg(test)]
mod tests;

use anyhow::Result;
use hmac::{Hmac, KeyInit, Mac};
use laztty_core::{DndEvent, DndInput, KittyDndPort, KittyDropStatus};
use sha2::Sha256;
use std::{
    collections::{HashMap, VecDeque},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows_sys::Win32::System::{
    Com::{COWAIT_DISPATCH_WINDOW_MESSAGES, COWAIT_INPUTAVAILABLE, CoWaitForMultipleHandles},
    Threading::{CreateEventW, SetEvent},
};

pub(super) fn registered_format(name: &str) -> u16 {
    static CACHE: OnceLock<Mutex<HashMap<String, u16>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(&id) = lock_or_recover(cache).get(name) {
        return id;
    }
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: The name is a null-terminated UTF-16 string.
    let id = unsafe {
        windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(wide.as_ptr()) as u16
    };
    if id != 0 {
        let mut cache = lock_or_recover(cache);
        // Format names are a fixed small set; the cap only guards against strangers.
        if cache.len() < 256 {
            cache.insert(name.to_owned(), id);
        }
    }
    id
}

/// Sends drag and drop requests to one pane.
#[derive(Clone)]
pub(crate) enum PaneLink {
    Direct(KittyDndPort),
    Session {
        pane: u64,
        sender: crate::session_client::DndSender,
    },
}

impl PaneLink {
    /// A direct pane answers at once. A session pane answers with a later event.
    pub(crate) fn send(&self, input: DndInput) -> Result<Option<KittyDropStatus>> {
        match self {
            Self::Direct(port) => port.send(0, input).map(Some),
            Self::Session { pane, sender } => sender.send(*pane, input).map(|()| None),
        }
    }

    fn send_data(&self, input: DndInput) -> Result<()> {
        match self {
            Self::Direct(port) => port.send(0, input).map(|_| ()),
            Self::Session { pane, sender } => sender.send_data(*pane, input),
        }
    }
}

struct Reader {
    transfer: u64,
    generation: Option<u64>,
    jobs: mpsc::Sender<DndEvent>,
    alive: Arc<AtomicBool>,
}

pub(crate) struct DragRoute {
    pub pane: u64,
    pub generation: u64,
    feed: mpsc::SyncSender<DndEvent>,
    wait: Arc<DragWait>,
}

pub(crate) struct DragInbox {
    events: mpsc::Receiver<DndEvent>,
    wait: Arc<DragWait>,
}

struct DragWait {
    ready: OwnedHandle,
    cancelled: AtomicBool,
}

impl DragRoute {
    pub(crate) fn channel(pane: u64, generation: u64) -> std::io::Result<(Self, DragInbox)> {
        // SAFETY: Create an unnamed auto-reset event and take ownership of it.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let wait = Arc::new(DragWait {
            // SAFETY: `handle` is non-null and freshly created by `CreateEventW` above.
            ready: unsafe { OwnedHandle::from_raw_handle(handle) },
            cancelled: AtomicBool::new(false),
        });
        let (feed, events) = mpsc::sync_channel(2048);
        Ok((
            Self {
                pane,
                generation,
                feed,
                wait: wait.clone(),
            },
            DragInbox { events, wait },
        ))
    }

    fn deliver(&self, event: DndEvent) {
        if matches!(
            event,
            DndEvent::DragError { index: None, .. } | DndEvent::DragCancelled { .. }
        ) || self.feed.try_send(event).is_err()
        {
            self.cancel();
        } else {
            self.signal();
        }
    }

    fn cancel(&self) {
        self.wait.cancelled.store(true, Ordering::Release);
        self.signal();
    }

    fn signal(&self) {
        // SAFETY: The event remains live through this reference.
        unsafe { SetEvent(self.wait.ready.as_raw_handle()) };
    }
}

impl Drop for DragRoute {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl DragInbox {
    pub(crate) fn cancelled(&self) -> bool {
        self.wait.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn next(&self, idle: Duration) -> Option<DndEvent> {
        while !self.cancelled() {
            match self.events.try_recv() {
                Ok(event) => return Some(event),
                Err(mpsc::TryRecvError::Disconnected) => return None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            let handle = self.wait.ready.as_raw_handle();
            let mut index = 0;
            // SAFETY: The event and index live for this wait. COM pumps the STA
            // while the pane supplies data. No host or renderer state is held.
            let status = unsafe {
                CoWaitForMultipleHandles(
                    (COWAIT_DISPATCH_WINDOW_MESSAGES | COWAIT_INPUTAVAILABLE) as u32,
                    idle.as_millis().try_into().unwrap_or(u32::MAX),
                    1,
                    &handle,
                    &mut index,
                )
            };
            if status < 0 {
                return None;
            }
        }
        None
    }
}

#[derive(Default)]
struct HubState {
    ui: VecDeque<(u64, DndEvent)>,
    status: HashMap<u64, (u64, KittyDropStatus)>,
    readers: HashMap<u64, Reader>,
    drag: Option<DragRoute>,
    cancelled: HashMap<u64, u64>,
    presented: HashMap<u64, (u64, HashMap<u32, Vec<u8>>)>,
    closed: bool,
}

/// Routes pane events of one window.
pub(crate) struct DndHub {
    state: Mutex<HubState>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl DndHub {
    pub(crate) fn new(wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            wake: Box::new(wake),
        })
    }

    pub(crate) fn deliver(&self, pane: u64, mut event: DndEvent) {
        if matches!(event, DndEvent::PaneEnded) {
            self.forget_pane(pane);
            return;
        }
        let mut state = lock_or_recover(&self.state);
        if state.closed {
            return;
        }
        match &mut event {
            DndEvent::DropStatus { hover, status } => {
                state.status.insert(pane, (*hover, *status));
                return;
            }
            DndEvent::DropStarted {
                transfer,
                generation,
            } => {
                if let Some(reader) = state.readers.get_mut(&pane)
                    && reader.transfer == *transfer
                {
                    reader.generation = Some(*generation);
                }
                return;
            }
            DndEvent::DropRejected { transfer } => {
                if state
                    .readers
                    .get(&pane)
                    .is_some_and(|reader| reader.transfer == *transfer)
                {
                    state
                        .readers
                        .remove(&pane)
                        .unwrap()
                        .alive
                        .store(false, Ordering::Release);
                }
                return;
            }
            DndEvent::Read { generation, .. } | DndEvent::CloseDirectory { generation, .. } => {
                if let Some(reader) = state.readers.get(&pane)
                    && reader.generation == Some(*generation)
                {
                    let _ = reader.jobs.send(event);
                    return;
                }
            }
            DndEvent::DropFinished { generation, .. } => {
                if state
                    .readers
                    .get(&pane)
                    .is_some_and(|reader| reader.generation == Some(*generation))
                {
                    let reader = state.readers.remove(&pane).unwrap();
                    reader.alive.store(false, Ordering::Release);
                }
                return;
            }
            DndEvent::DragData { generation, .. }
            | DndEvent::DragFile { generation, .. }
            | DndEvent::DragError { generation, .. } => {
                if let Some(route) = &state.drag
                    && route.pane == pane
                    && route.generation == *generation
                {
                    route.deliver(event);
                }
                return;
            }
            DndEvent::DragCancelled { generation } => {
                state.presented.remove(&pane);
                let cancelled = state.cancelled.entry(pane).or_default();
                *cancelled = (*cancelled).max(*generation);
                if let Some(route) = &state.drag
                    && route.pane == pane
                    && route.generation == *generation
                {
                    route.cancel();
                }
                return;
            }
            DndEvent::DragPresented {
                generation,
                index,
                data,
            } => {
                let (current, buffers) = state.presented.entry(pane).or_default();
                if *current != *generation {
                    buffers.clear();
                    *current = *generation;
                }
                buffers.entry(*index).or_default().append(&mut data.0);
                return;
            }
            DndEvent::DragStart {
                generation,
                presented,
                ..
            } => {
                if let Some((current, buffers)) = state.presented.remove(&pane)
                    && current == *generation
                {
                    for (index, data) in buffers {
                        if let Some(prepared) = presented.get_mut(index as usize) {
                            *prepared = Some(laztty_core::DndBytes(data));
                        }
                    }
                }
            }
            DndEvent::PaneEnded => unreachable!(),
        }
        state.ui.push_back((pane, event));
        drop(state);
        (self.wake)();
    }

    pub(crate) fn take_ui(&self) -> Vec<(u64, DndEvent)> {
        lock_or_recover(&self.state).ui.drain(..).collect()
    }

    pub(crate) fn status(&self, pane: u64, hover: u64) -> Option<KittyDropStatus> {
        let state = lock_or_recover(&self.state);
        let &(current, status) = state.status.get(&pane)?;
        (current == hover).then_some(status)
    }

    /// Serve reads of the next drop on `pane` from `jobs`.
    pub(crate) fn start_reader(
        &self,
        pane: u64,
        transfer: u64,
        jobs: mpsc::Sender<DndEvent>,
        alive: Arc<AtomicBool>,
    ) {
        let mut state = lock_or_recover(&self.state);
        if let Some(previous) = state.readers.insert(
            pane,
            Reader {
                transfer,
                generation: None,
                jobs,
                alive,
            },
        ) {
            previous.alive.store(false, Ordering::Release);
        }
    }

    /// The pane declined the drop: its prepared transfer has nothing to serve.
    pub(crate) fn stop_reader(&self, pane: u64, transfer: u64) {
        let mut state = lock_or_recover(&self.state);
        if state
            .readers
            .get(&pane)
            .is_some_and(|reader| reader.transfer == transfer)
            && let Some(reader) = state.readers.remove(&pane)
        {
            reader.alive.store(false, Ordering::Release);
        }
    }

    pub(crate) fn start_drag(&self, route: DragRoute) -> bool {
        let mut state = lock_or_recover(&self.state);
        if state.closed
            || state.drag.is_some()
            || state
                .cancelled
                .get(&route.pane)
                .is_some_and(|&generation| route.generation <= generation)
        {
            return false;
        }
        state.drag = Some(route);
        true
    }

    pub(crate) fn finish_drag(&self) {
        lock_or_recover(&self.state).drag = None;
    }

    /// A drag from this window is in progress.
    pub(crate) fn dragging(&self) -> bool {
        lock_or_recover(&self.state).drag.is_some()
    }

    /// Release the transfers of a pane that ended.
    pub(crate) fn forget_pane(&self, pane: u64) {
        let mut state = lock_or_recover(&self.state);
        state.status.remove(&pane);
        state.cancelled.remove(&pane);
        state.presented.remove(&pane);
        if let Some(reader) = state.readers.remove(&pane) {
            reader.alive.store(false, Ordering::Release);
        }
        if state.drag.as_ref().is_some_and(|route| route.pane == pane) {
            state.drag = None;
        }
        state.ui.retain(|(owner, _)| *owner != pane);
    }

    pub(crate) fn close(&self) {
        let mut state = lock_or_recover(&self.state);
        state.closed = true;
        state.drag = None;
        for (_, reader) in state.readers.drain() {
            reader.alive.store(false, Ordering::Release);
        }
        state.ui.clear();
        state.presented.clear();
    }
}

impl Drop for DndHub {
    fn drop(&mut self) {
        for reader in self.state.get_mut().unwrap().readers.values() {
            reader.alive.store(false, Ordering::Release);
        }
    }
}

/// The kitty machine id: HMAC-SHA256 of the Windows MachineGuid.
pub(crate) fn machine_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        machine_guid().map_or_else(String::new, |guid| {
            format!(
                "1:{}",
                hmac_sha256_hex(b"tty-dnd-protocol-machine-id", guid.as_bytes())
            )
        })
    })
}

fn machine_guid() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };
    let mut buffer = [0u16; 128];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: The value is written into this buffer, whose byte size is passed.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows_sys::w!("SOFTWARE\\Microsoft\\Cryptography"),
            windows_sys::w!("MachineGuid"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let len = (size as usize / 2).min(buffer.len());
    let text = String::from_utf16(&buffer[..len]).ok()?;
    Some(text.trim_end_matches('\0').trim_end().to_owned())
}

/// RFC 2104 HMAC with SHA-256, hex encoded.
fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    let mut hmac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any length");
    hmac.update(message);
    data_encoding::HEXLOWER.encode(&hmac.finalize().into_bytes())
}
