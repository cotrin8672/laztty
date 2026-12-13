//! Per-PTY program resume. Each launch has its own queue and process handles.
//! The monitor publishes only the selected candidate to the local workspace writer.
mod inspector;
mod owners;
mod protocol;
#[cfg(test)]
mod tests;

use super::{Wake, persistence::Candidates};
use crate::session_pipe::Scope;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
pub(super) use inspector::elevated;
use inspector::{Identity, Inspector};

pub(super) struct JobPeer(Identity);

/// Shared only by a hook launch and its own PTY monitor.
pub(super) type Hook = Arc<OnceLock<(JobPeer, PathBuf)>>;

/// Check the executable as well as the Windows logon already checked by the
/// session pipe. A hook client must be a direct child of this exact shell.
pub(super) fn job_peer(root: Option<u32>, peer: u32) -> Option<JobPeer> {
    let identity = Inspector::new(root.unwrap_or(peer))
        .ok()?
        .inspect(peer)
        .ok()?;
    if root.is_some_and(|root| identity.ancestry != [root, peer]) {
        return None;
    }
    (std::env::current_exe().ok()? == identity.image()?).then_some(JobPeer(identity))
}
use laztty_core::{TerminalSession, lock_or_recover};
use laztty_session::PaneId;
use owners::{Choice, Owners};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(super) struct Policy {
    keep_candidates: bool,
    eligible: bool,
    dirty: Arc<AtomicBool>,
    panes: Mutex<BTreeMap<PaneId, Weak<Observation>>>,
}

impl Policy {
    pub(super) fn with_elevation(
        scope: Scope,
        enabled: bool,
        storage_ready: bool,
        elevated: impl FnOnce() -> std::io::Result<bool>,
    ) -> Self {
        let keep_candidates = enabled && storage_ready && scope == Scope::Logon;
        Self {
            panes: Mutex::default(),
            dirty: Arc::default(),
            keep_candidates,
            eligible: keep_candidates && matches!(elevated(), Ok(false)),
        }
    }

    /// An elevated or unverified process cannot collect reports. The user's
    /// ask setting still protects existing records from implicit discard.
    pub(super) fn keep_candidates(&self) -> bool {
        self.keep_candidates
    }

    pub(super) fn enabled(&self) -> bool {
        self.eligible
    }

    pub(super) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Called only after the terminal has published its final output.
    pub(super) fn can_reap(&self, pane: PaneId) -> bool {
        let slot = lock_or_recover(&self.panes)
            .get(&pane)
            .and_then(Weak::upgrade);
        slot.is_none_or(|observation| observation.root_exit(Instant::now()).is_none())
    }

    pub(super) fn forget(&self, pane: PaneId) {
        if let Some(slot) = lock_or_recover(&self.panes).remove(&pane)
            && let Some(observation) = slot.upgrade()
        {
            observation.disable();
        }
    }

    /// Called under the live session lock. All process queries and conversion
    /// to the persistence schema happen on the monitor thread.
    pub(super) fn candidates(&self) -> Candidates {
        lock_or_recover(&self.panes)
            .iter()
            .filter_map(|(&id, slot)| {
                let pane = slot.upgrade()?;
                let state = lock_or_recover(&pane.state);
                let choice = state.choice.as_ref()?;
                Some((id, choice.record.clone()))
            })
            .collect()
    }

    pub(super) fn bind(
        &self,
        id: PaneId,
        pending: Pending,
        terminal: &TerminalSession,
        shell: Option<super::session::ShellImage>,
        hook: Option<Hook>,
    ) {
        self.register(id, &pending.inbox.observation);
        pending.bind(terminal, shell, hook);
    }

    fn register(&self, id: PaneId, observation: &Arc<Observation>) {
        // A new PTY never shares a queue or an observation with its predecessor.
        let mut panes = lock_or_recover(&self.panes);
        panes.retain(|_, pane| pane.strong_count() != 0);
        observation.bind();
        let slot = Arc::downgrade(observation);
        if let Some(previous) = panes.insert(id, slot).and_then(|old| old.upgrade()) {
            previous.disable();
        }
    }

    pub(super) fn prepare(&self, local: bool, wake: Wake) -> Option<Pending> {
        if !self.enabled() || !local {
            return None;
        }
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).ok()?;
        Some(Pending::new(
            URL_SAFE_NO_PAD.encode(bytes),
            wake,
            self.dirty.clone(),
        ))
    }
}

struct Report {
    body: protocol::Authenticated,
    received: u64,
}

#[derive(Default)]
struct Snapshot {
    bound: bool,
    processed: u64,
    choice: Option<Choice>,
    disabled: bool,
    reap_at: Option<Instant>,
}

struct Observation {
    state: Mutex<Snapshot>,
    wake: Wake,
    dirty: Arc<AtomicBool>,
}

impl Observation {
    fn notify(&self) {
        // A terminal wake may already be queued. Publish the flag first so
        // draining that wake also observes this candidate change.
        self.dirty.store(true, Ordering::Release);
        self.wake.ready();
    }

    // The pane's deadline also bounds a surviving job. Repeated output wakes
    // must never restart it or extend a pending owner's earlier deadline.
    fn root_exit(&self, now: Instant) -> Option<Duration> {
        let mut state = lock_or_recover(&self.state);
        let choice = state.choice.as_mut()?;
        let deadline = choice.exited.unwrap_or(now) + owners::GRACE;
        choice.mark_pending();
        if state.reap_at.is_none() {
            state.reap_at = Some(deadline);
            self.notify();
        }
        let remaining = state.reap_at?.saturating_duration_since(now);
        if remaining.is_zero() {
            self.clear(&mut state);
            return None;
        }
        Some(remaining)
    }

    fn publish(&self, mut choice: Option<Choice>, processed: bool) {
        let mut state = lock_or_recover(&self.state);
        if state.disabled {
            return;
        }
        if processed {
            state.processed += 1;
        }
        if let Some(deadline) = state.reap_at {
            if Instant::now() >= deadline || choice.is_none() {
                self.clear(&mut state);
                return;
            }
            if let Some(next) = &mut choice {
                if state
                    .choice
                    .as_ref()
                    .is_some_and(|old| old.record.record_id == next.record.record_id)
                {
                    return;
                }
                next.mark_pending();
            }
        }
        if state.choice != choice {
            state.choice = choice;
            self.notify();
        }
    }

    fn bind(&self) {
        let mut state = lock_or_recover(&self.state);
        state.bound = true;
        // An overflow before spawn returned belongs only to a successful launch.
        if state.disabled {
            self.wake.ready();
        }
    }

    fn disable(&self) {
        self.clear(&mut lock_or_recover(&self.state));
    }

    fn clear(&self, state: &mut Snapshot) {
        if !state.disabled {
            let changed = state.choice.take().is_some();
            state.disabled = true;
            if state.bound && changed {
                self.notify();
            } else if state.bound {
                self.wake.ready();
            }
        }
    }
}

pub(super) struct Inbox {
    pub(super) token: String,
    tx: mpsc::SyncSender<Report>,
    observation: Arc<Observation>,
}

impl Inbox {
    pub(super) fn receive(&self, body: Vec<u8>) {
        // Unauthenticated output cannot consume queue capacity or invalidate a candidate.
        let Some(body) = protocol::authenticate(body, self.token.as_bytes()) else {
            return;
        };
        let Ok(time) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            self.observation.disable();
            return;
        };
        // Never block the terminal worker on a process query. Losing even one
        // clear invalidates this PTY's entire stream until the next launch.
        if self
            .tx
            .try_send(Report {
                body,
                received: time.as_secs(),
            })
            .is_err()
        {
            self.observation.disable();
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        // A bound monitor drains any queued clear before it handles EOF.
        if !lock_or_recover(&self.observation.state).bound {
            self.observation.disable();
        }
    }
}

pub(super) struct Pending {
    pub(super) inbox: Arc<Inbox>,
    rx: mpsc::Receiver<Report>,
}

impl Pending {
    fn new(token: String, wake: Wake, dirty: Arc<AtomicBool>) -> Self {
        let (tx, rx) = mpsc::sync_channel(64);
        let observation = Arc::new(Observation {
            state: Mutex::default(),
            wake,
            dirty,
        });
        Self {
            rx,
            inbox: Arc::new(Inbox {
                token,
                tx,
                observation,
            }),
        }
    }

    fn bind(
        self,
        terminal: &TerminalSession,
        shell: Option<super::session::ShellImage>,
        hook: Option<Hook>,
    ) {
        if lock_or_recover(&self.inbox.observation.state).disabled {
            return;
        }
        // portable-pty's cloned child killer still holds the process handle.
        // Pin the exact root before launching the inspector thread.
        let Some(inspector) = terminal
            .root_process_id()
            .and_then(|pid| Inspector::new(pid).ok())
        else {
            self.inbox.observation.disable();
            return;
        };
        let owners = Owners::new(
            shell.is_some_and(|configured| inspector.is_shell(&configured)),
            hook,
        );
        let observation = self.inbox.observation.clone();
        let result = thread::Builder::new()
            .name("resume owners".into())
            .spawn(move || {
                monitor(self.rx, inspector, &observation, owners);
            });
        if result.is_err() {
            self.inbox.observation.disable();
        }
    }
}

fn monitor(
    rx: mpsc::Receiver<Report>,
    inspector: Inspector,
    output: &Observation,
    mut owners: Owners,
) {
    let mut watching = false;
    loop {
        // No timer runs on idle panes. A retained handle identifies one process
        // generation; clearing a record drops its handle without a late callback.
        let report = if watching {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(report) => Some(report),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            let Ok(report) = rx.recv() else { break };
            Some(report)
        };
        if lock_or_recover(&output.state).disabled {
            break;
        }
        if let Some(report) = &report {
            owners.apply(&report.body, report.received, |pid| inspector.inspect(pid));
        }
        owners.refresh(Instant::now());
        let choice = owners.choice();
        watching = choice.is_some();
        output.publish(choice, report.is_some());
    }
    // The sender may disappear before the mux reaps this PTY. Keep the
    // observation alive through its deadline even after releasing all handles.
    drop(owners);
    drop(inspector);
    if let Some(remaining) = output.root_exit(Instant::now()) {
        thread::sleep(remaining);
        output.disable();
    }
}
