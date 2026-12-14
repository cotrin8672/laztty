//! Per-PTY program resume. Each launch has its own queue and process handles.
//! No command is persisted, forwarded to a view, or run by this monitor.
mod inspector;
mod owners;
mod protocol;
#[cfg(test)]
mod tests;

use super::Wake;
use crate::session_pipe::Scope;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use inspector::Inspector;
use laztty_core::{TerminalSession, lock_or_recover};
use laztty_session::PaneId;
use owners::{Choice, Owners};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(super) struct Policy {
    eligible: bool,
    panes: Mutex<BTreeMap<PaneId, Weak<Observation>>>,
}

impl Policy {
    pub(super) fn new(scope: Scope, enabled: bool, storage_ready: bool) -> Self {
        Self::with_elevation(scope, enabled, storage_ready, inspector::elevated)
    }

    fn with_elevation(
        scope: Scope,
        enabled: bool,
        storage_ready: bool,
        elevated: impl FnOnce() -> std::io::Result<bool>,
    ) -> Self {
        Self {
            panes: Mutex::default(),
            eligible: enabled
                && storage_ready
                && scope == Scope::Logon
                && matches!(elevated(), Ok(false)),
        }
    }

    pub(super) fn bind(&self, id: PaneId, pending: Pending, terminal: &TerminalSession) {
        // A new PTY never shares a queue or an observation with its predecessor.
        let mut panes = lock_or_recover(&self.panes);
        panes.retain(|_, pane| pane.strong_count() != 0);
        pending.inbox.observation.bind();
        let slot = Arc::downgrade(&pending.inbox.observation);
        if let Some(previous) = panes.insert(id, slot).and_then(|old| old.upgrade()) {
            previous.disable();
        }
        drop(panes);
        pending.bind(terminal);
    }

    pub(super) fn prepare(&self, local: bool, wake: Wake) -> Option<Pending> {
        if !self.eligible || !local {
            return None;
        }
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).ok()?;
        Some(Pending::new(URL_SAFE_NO_PAD.encode(bytes), wake))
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
}

struct Observation {
    state: Mutex<Snapshot>,
    wake: Wake,
}

impl Observation {
    fn bind(&self) {
        let mut state = lock_or_recover(&self.state);
        state.bound = true;
        // An overflow before spawn returned belongs only to a successful launch.
        if state.disabled {
            self.wake.ready();
        }
    }

    fn disable(&self) {
        let mut state = lock_or_recover(&self.state);
        if !state.disabled {
            state.choice = None;
            state.disabled = true;
            if state.bound {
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
        self.observation.disable();
    }
}

pub(super) struct Pending {
    pub(super) inbox: Arc<Inbox>,
    rx: mpsc::Receiver<Report>,
}

impl Pending {
    fn new(token: String, wake: Wake) -> Self {
        let (tx, rx) = mpsc::sync_channel(64);
        let observation = Arc::new(Observation {
            state: Mutex::default(),
            wake,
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

    fn bind(self, terminal: &TerminalSession) {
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
        let observation = self.inbox.observation.clone();
        let result = thread::Builder::new()
            .name("resume owners".into())
            .spawn(move || {
                monitor(self.rx, inspector, &observation);
            });
        if result.is_err() {
            self.inbox.observation.disable();
        }
    }
}

fn monitor(rx: mpsc::Receiver<Report>, inspector: Inspector, output: &Observation) {
    let mut owners = Owners::default();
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
        let mut state = lock_or_recover(&output.state);
        if state.disabled {
            break;
        }
        if report.is_some() {
            state.processed += 1;
        }
        let changed = state.choice != choice;
        state.choice = choice;
        if changed {
            output.wake.ready();
        }
    }
}
