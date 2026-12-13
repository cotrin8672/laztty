//! Exactly one worker owns the lease. The session enqueues complete logical
//! layouts in mutation order; only the worker merges durable per-pane data.
use super::{Lease, model::ShutdownState};
use crate::session_server::Wake;
use anyhow::{Context, Result, ensure};
use laztty_session::{MuxSnapshot, PaneSnapshot};
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver, Sender},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Layout = MuxSnapshot<()>;
const COALESCE: Duration = Duration::from_millis(250);

struct Save {
    layout: Option<Layout>,
    ack: Option<Sender<Result<()>>>,
}

#[derive(Default)]
struct Status {
    deleted: AtomicBool,
    stopped: AtomicBool,
    #[cfg(test)]
    panic_in_save: AtomicBool,
    #[cfg(test)]
    stop_worker: AtomicBool,
    #[cfg(test)]
    failed: std::sync::atomic::AtomicUsize,
    wake: OnceLock<Wake>,
}

impl Status {
    fn notify(&self) {
        if let Some(wake) = self.wake.get() {
            wake.ready();
        }
    }
}

pub(in crate::session_server) struct Writer {
    tx: Mutex<Option<Sender<Save>>>,
    worker: Option<thread::JoinHandle<()>>,
    status: Arc<Status>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Dropping an unpublished session must synchronously release its name.
        drop(laztty_core::lock_or_recover(&self.tx).take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(in crate::session_server) struct Pending(Option<Receiver<Result<()>>>);

impl Pending {
    pub(in crate::session_server) fn wait(self) -> Result<()> {
        match self.0 {
            None => Ok(()),
            Some(rx) => rx
                .recv()
                .context("workspace writer stopped without confirmation")?,
        }
    }
}

impl Writer {
    pub(super) fn start(lease: Lease) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Status::default());
        let shared = Arc::clone(&status);
        let worker = thread::Builder::new()
            .name("workspace writer".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(lease, rx, shared.clone());
                }));
                if result.is_err() {
                    shared.stopped.store(true, Ordering::Release);
                    tracing::error!(
                        "workspace writer stopped unexpectedly; retaining the last confirmed save"
                    );
                    shared.notify();
                }
            })?;
        Ok(Self {
            tx: Mutex::new(Some(tx)),
            worker: Some(worker),
            status,
        })
    }

    pub(in crate::session_server) fn notify_on_deletion(&self, wake: Wake) {
        let _ = self.status.wake.set(wake);
    }

    // A poisoned session is an abnormal stop, never an explicit deletion.
    // Disconnect the queue so stale attachments cannot publish a tombstone.
    pub(in crate::session_server) fn abandon(&self) {
        drop(laztty_core::lock_or_recover(&self.tx).take());
        self.status.notify();
    }

    pub(in crate::session_server) fn abandoned(&self) -> bool {
        self.status.stopped.load(Ordering::Acquire)
            || laztty_core::lock_or_recover(&self.tx).is_none()
    }

    #[cfg(test)]
    pub(in crate::session_server) fn panic_next(&self, stop_worker: bool) {
        let flag = if stop_worker {
            &self.status.stop_worker
        } else {
            &self.status.panic_in_save
        };
        flag.store(true, Ordering::Release);
    }

    pub(in crate::session_server) fn deleted(&self) -> bool {
        self.status.deleted.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(in crate::session_server) fn failures(&self) -> usize {
        self.status.failed.load(Ordering::Acquire)
    }

    pub(in crate::session_server) fn save(
        &self,
        layout: Option<Layout>,
        urgent: bool,
    ) -> Result<Pending> {
        let (ack, completion) = if urgent || layout.is_none() {
            let (tx, rx) = mpsc::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        laztty_core::lock_or_recover(&self.tx)
            .as_ref()
            .context("abnormal session stop; workspace retained for recovery")?
            .send(Save { layout, ack })
            .map_err(|_| {
                // The worker's original wake may have been drained while the
                // session was live. Closing it must trigger a fresh check.
                self.status.notify();
                anyhow::anyhow!("workspace writer stopped; last confirmed save retained")
            })?;
        Ok(Pending(completion))
    }
}

// Keep the original deadline through a continuous stream of divider
// changes. An urgent snapshot replaces the pending one and ends this batch.
fn coalesce(mut save: Save, mut receive: impl FnMut(Instant) -> Option<Save>) -> Save {
    let deadline = Instant::now() + COALESCE;
    while save.ack.is_none() {
        let Some(next) = receive(deadline) else {
            break;
        };
        save = next;
    }
    save
}

// A new snapshot or deletion supersedes a failed layout.
fn next_save(rx: &Receiver<Save>, failed: Option<Save>, delay: Duration) -> Option<(Save, bool)> {
    let Some(failed) = failed else {
        return rx.recv().ok().map(|save| (save, false));
    };
    match rx.recv_timeout(delay) {
        Ok(newer) => Some((newer, false)),
        Err(mpsc::RecvTimeoutError::Timeout) => Some((failed, true)),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
    }
}

fn run(mut lease: Lease, rx: Receiver<Save>, status: Arc<Status>) {
    let mut retry = None;
    let mut delay = COALESCE;
    while let Some((mut save, retrying)) = next_save(&rx, retry.take(), delay) {
        if !retrying {
            save = coalesce(save, |deadline| {
                let remaining = deadline.checked_duration_since(Instant::now())?;
                rx.recv_timeout(remaining).ok()
            });
        }
        #[cfg(test)]
        assert!(
            !status.stop_worker.swap(false, Ordering::AcqRel),
            "injected writer exit"
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            assert!(
                !status.panic_in_save.swap(false, Ordering::AcqRel),
                "injected save panic"
            );
            lease.save_layout(save.layout.clone())
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("workspace save interrupted")));
        if result.is_ok() && lease.state.shutdown_state == ShutdownState::Deleted {
            // A disconnected attachment may keep Session alive. Release the
            // lock before reporting success so the name can be reused now.
            drop(lease);
            status.deleted.store(true, Ordering::Release);
            status.notify();
            if let Some(ack) = save.ack {
                let _ = ack.send(result);
            }
            return;
        }
        let reschedule = lease.publish.is_none()
            && result.as_ref().is_err_and(|error| {
                save.layout.is_none() || !retrying || super::disk::should_retry(error)
            });
        delay = if retrying {
            (delay * 2).min(Duration::from_secs(5))
        } else {
            COALESCE
        };
        if let Err(error) = &result {
            #[cfg(test)]
            status.failed.fetch_add(1, Ordering::Release);
            tracing::error!("workspace save failed: {error:#}");
        }
        if let Some(ack) = save.ack.take() {
            let _ = ack.send(
                result.context("workspace save unconfirmed; in-memory changes may already apply"),
            );
        }
        if reschedule {
            retry = Some(save);
        }
    }
}

impl Lease {
    fn save_layout(&mut self, layout: Option<Layout>) -> Result<()> {
        let mut next = self.state.clone();
        next.layout = if let Some(snapshot) = layout {
            let mut previous = BTreeMap::new();
            if let Some(saved) = next.layout.take() {
                ensure!(
                    snapshot.next_pane_id >= saved.next_pane_id
                        && snapshot.next_tab_id >= saved.next_tab_id,
                    "workspace IDs went backwards"
                );
                ensure!(
                    snapshot
                        .tabs
                        .iter()
                        .all(|tab| tab.id.get() >= saved.next_tab_id
                            || saved.tabs.iter().any(|old| old.id == tab.id)),
                    "retired tab ID"
                );
                for pane in saved.panes {
                    previous.insert(pane.id, pane.data);
                }
                ensure!(
                    snapshot
                        .panes
                        .iter()
                        .all(|p| previous.contains_key(&p.id) || p.id >= saved.next_pane_id),
                    "retired pane ID"
                );
            }
            Some(MuxSnapshot {
                next_tab_id: snapshot.next_tab_id,
                next_pane_id: snapshot.next_pane_id,
                last_location: snapshot.last_location,
                tabs: snapshot.tabs,
                panes: snapshot
                    .panes
                    .into_iter()
                    .map(|p| PaneSnapshot {
                        id: p.id,
                        kind: p.kind,
                        start_dir: p.start_dir,
                        data: previous.remove(&p.id).unwrap_or_default(),
                    })
                    .collect(),
            })
        } else {
            next.shutdown_state = ShutdownState::Deleted;
            None
        };
        self.commit(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_deletion_supersedes_a_failed_layout_and_disconnect_cancels_retry() {
        let (tx, rx) = mpsc::channel();
        let failed = || {
            Some(Save {
                layout: Some(super::super::tests::layout(())),
                ack: None,
            })
        };
        tx.send(Save {
            layout: None,
            ack: None,
        })
        .unwrap();
        let (next, retrying) = next_save(&rx, failed(), Duration::ZERO).unwrap();
        assert!(!retrying && next.layout.is_none());
        let (next, retrying) = next_save(&rx, failed(), Duration::ZERO).unwrap();
        assert!(retrying && next.layout.is_some());
        drop(tx);
        assert!(next_save(&rx, failed(), Duration::ZERO).is_none());
    }

    #[test]
    fn continuous_changes_keep_one_deadline_and_end_at_the_first_urgent_save() {
        let delayed = || Save {
            layout: None,
            ack: None,
        };
        let (tx, rx) = mpsc::channel();
        let mut stream = [
            delayed(),
            delayed(),
            Save {
                layout: None,
                ack: Some(tx),
            },
        ]
        .into_iter();
        let mut first = None;
        let last = coalesce(delayed(), |deadline| {
            assert_eq!(*first.get_or_insert(deadline), deadline);
            Some(stream.next().expect("must stop at urgent save"))
        });
        last.ack.unwrap().send(Ok(())).unwrap();
        rx.recv().unwrap().unwrap();
    }

    #[test]
    fn queued_delayed_saves_commit_only_the_latest_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let store = super::super::Store::isolated(root.path().join("v1")).unwrap();
        let lease = store.reserve("batch").unwrap();
        let (tx, rx) = mpsc::channel();
        for next_pane_id in [2, 3] {
            let mut layout = super::super::tests::layout(());
            layout.next_pane_id = next_pane_id;
            tx.send(Save {
                layout: Some(layout),
                ack: None,
            })
            .unwrap();
        }
        drop(tx);
        run(lease, rx, Arc::default());
        let saved = store.saved("batch");
        assert_eq!(saved.saved_generation, 1);
        assert_eq!(saved.layout.unwrap().next_pane_id, 3);
    }
}
