//! Exactly one worker owns the lease. The session enqueues complete logical
//! layouts and candidate sets together in mutation order. The worker retains
//! other per-pane metadata for surviving pane IDs.
use super::{
    Candidates, Lease,
    model::{Claim, Outcome, ShutdownState},
};
use crate::session_server::Wake;
use anyhow::{Context, Result, ensure};
use laztty_session::MuxSnapshot;
use laztty_session::PaneId;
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
    candidates: Candidates,
    ack: Option<Ack>,
}

enum Ack {
    Caller(Sender<Result<()>>),
    Report,
    Decision(PaneId, Outcome, Sender<Result<()>>),
    Clean(Sender<Result<()>>),
}

impl Ack {
    fn finish(self, result: Result<()>, status: &Status) {
        match self {
            Self::Caller(tx) | Self::Decision(_, _, tx) | Self::Clean(tx) => {
                let _ = tx.send(result);
            }
            Self::Report => {
                status.report_pending.store(false, Ordering::Release);
                if let Some(wake) = status.wake.get() {
                    wake.ready();
                }
            }
        }
    }
}

#[derive(Default)]
struct Status {
    deleted: AtomicBool,
    clean: AtomicBool,
    report_pending: AtomicBool,
    #[cfg(test)]
    pause: Mutex<Option<(Sender<()>, Receiver<()>)>>,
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
    was_clean: bool,
    recovered: Candidates,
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
    pub(in crate::session_server) fn wait_until(self, deadline: Instant) -> Result<()> {
        self.0
            .context("missing shutdown confirmation")?
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("workspace shutdown not confirmed before deadline")?
    }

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
        let was_clean = lease.was_clean;
        let recovered = lease
            .state
            .layout
            .iter()
            .flat_map(|layout| &layout.panes)
            .filter_map(|pane| {
                pane.data
                    .resume
                    .clone()
                    .map(|resume| (pane.id, Arc::new(resume)))
            })
            .collect();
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
            was_clean,
            recovered,
            tx: Mutex::new(Some(tx)),
            worker: Some(worker),
            status,
        })
    }

    pub(in crate::session_server) fn take_candidates(&mut self) -> Candidates {
        std::mem::take(&mut self.recovered)
    }

    pub(in crate::session_server) fn was_clean(&self) -> bool {
        self.was_clean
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

    #[cfg(test)]
    pub(super) fn save(&self, layout: Option<Layout>, urgent: bool) -> Result<Pending> {
        self.save_with_candidates(layout, urgent, Candidates::new())
    }

    // Called under Live by the session's output consumer. While one report
    // is being written, leave the policy dirty. Its acknowledgement wakes
    // the consumer to snapshot the latest value, including a possible clear.
    pub(in crate::session_server) fn report_pending(&self) -> bool {
        self.status.report_pending.load(Ordering::Acquire)
    }

    pub(in crate::session_server) fn save_report(
        &self,
        layout: Layout,
        candidates: Candidates,
    ) -> Result<()> {
        self.status.report_pending.store(true, Ordering::Release);
        self.enqueue(Save {
            layout: Some(layout),
            candidates,
            ack: Some(Ack::Report),
        })
    }

    pub(in crate::session_server) fn save_with_candidates(
        &self,
        layout: Option<Layout>,
        urgent: bool,
        candidates: Candidates,
    ) -> Result<Pending> {
        let (ack, completion) = if urgent || layout.is_none() {
            let (tx, rx) = mpsc::channel();
            (Some(Ack::Caller(tx)), Some(rx))
        } else {
            (None, None)
        };
        self.enqueue(Save {
            layout,
            candidates,
            ack,
        })?;
        Ok(Pending(completion))
    }

    #[cfg(test)]
    pub(in crate::session_server) fn pause_choice(&self) -> (Receiver<()>, Sender<()>) {
        let (entered, ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        *self.status.pause.lock().unwrap() = Some((entered, wait));
        (ready, resume)
    }

    pub(in crate::session_server) fn discard(
        &self,
        layout: Layout,
        candidates: Candidates,
        pane: PaneId,
    ) -> Result<Pending> {
        self.decision(layout, candidates, pane, Outcome::Skipped)
    }

    pub(in crate::session_server) fn claim(
        &self,
        layout: Layout,
        candidates: Candidates,
        pane: PaneId,
    ) -> Result<Pending> {
        self.decision(layout, candidates, pane, Outcome::Claimed)
    }

    fn decision(
        &self,
        layout: Layout,
        candidates: Candidates,
        pane: PaneId,
        outcome: Outcome,
    ) -> Result<Pending> {
        let (tx, rx) = mpsc::channel();
        self.enqueue(Save {
            layout: Some(layout),
            candidates,
            ack: Some(Ack::Decision(pane, outcome, tx)),
        })?;
        Ok(Pending(Some(rx)))
    }

    pub(in crate::session_server) fn clean(&self) -> bool {
        self.status.clean.load(Ordering::Acquire)
    }

    pub(in crate::session_server) fn shutdown(
        &self,
        layout: Layout,
        candidates: Candidates,
    ) -> Result<Pending> {
        let (tx, rx) = mpsc::channel();
        self.enqueue(Save {
            layout: Some(layout),
            candidates,
            ack: Some(Ack::Clean(tx)),
        })?;
        Ok(Pending(Some(rx)))
    }

    fn enqueue(&self, save: Save) -> Result<()> {
        laztty_core::lock_or_recover(&self.tx)
            .as_ref()
            .context("abnormal session stop; workspace retained for recovery")?
            .send(save)
            .map_err(|_| {
                // The worker's original wake may have been drained while the
                // session was live. Closing it must trigger a fresh check.
                self.status.notify();
                anyhow::anyhow!("workspace writer stopped; last confirmed save retained")
            })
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
    let mut published = false;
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
            lease.save_layout(&save, &status)
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("workspace save interrupted")));
        // The clean snapshot is a terminal barrier. A late close or output
        // report must never replace it, even when the final write failed.
        if let Some(Ack::Clean(tx)) = &save.ack {
            drop(rx);
            drop(lease);
            status.clean.store(result.is_ok(), Ordering::Release);
            let _ = tx.send(result);
            return;
        }
        if result.is_ok() && lease.state.shutdown_state == ShutdownState::Deleted {
            // A disconnected attachment may keep Session alive. Release the
            // lock before reporting success so the name can be reused now.
            drop(lease);
            status.deleted.store(true, Ordering::Release);
            status.notify();
            if let Some(ack) = save.ack {
                ack.finish(result, &status);
            }
            return;
        }
        // An unsuccessful save_initial aborts setup. A delayed retry could
        // otherwise advance the generation after the caller saw a failure.
        published |= result.is_ok();
        let reschedule = published
            && result.as_ref().is_err_and(|error| {
                save.layout.is_none() || !retrying || super::disk::should_retry(error)
            })
            && lease.can_retry(&save);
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
            ack.finish(
                result.context("workspace save unconfirmed; in-memory changes may already apply"),
                &status,
            );
        }
        if reschedule {
            retry = Some(save);
        }
    }
}

impl Lease {
    fn decision(&self, save: &Save, pane: PaneId) -> Result<Claim> {
        let data = &self
            .state
            .layout
            .as_ref()
            .and_then(|layout| layout.panes.iter().find(|p| p.id == pane))
            .context("missing decision pane")?
            .data;
        let record = data.resume.as_ref().context("no pending record")?;
        ensure!(
            save.candidates.get(&pane).map(Arc::as_ref) == Some(record),
            "stale program decision"
        );
        Ok(Claim {
            workspace_id: self.state.workspace_id.clone(),
            run_epoch: self.state.last_run_epoch,
            pane_id: pane,
            pane_epoch: data.pane_epoch,
            record_id: record.record_id.clone(),
            expected_revision: self.state.saved_generation,
        })
    }

    fn can_retry(&self, save: &Save) -> bool {
        // A stale request must not replace a newer candidate on retry.
        match &save.ack {
            Some(Ack::Decision(pane, _, _)) => self.decision(save, *pane).is_ok(),
            _ => true,
        }
    }

    fn save_layout(&mut self, save: &Save, _status: &Status) -> Result<()> {
        let mut next = self.merge_layout(save.layout.clone(), &save.candidates)?;
        // A decision is a one-shot operation. On error the acknowledgement is
        // taken before retry, so a delayed retry only saves the original tree.
        if let Some(Ack::Decision(pane, outcome, _)) = &save.ack {
            #[cfg(test)]
            if let Some((entered, wait)) = _status.pause.lock().unwrap().take() {
                let _ = entered.send(());
                let _ = wait.recv_timeout(Duration::from_secs(20));
            }
            next.decide(self.decision(save, *pane)?, *outcome)?;
        } else if matches!(save.ack, Some(Ack::Clean(_))) {
            next.shutdown_state = ShutdownState::Clean;
        }
        self.commit(next)
    }

    fn merge_layout(
        &self,
        layout: Option<Layout>,
        candidates: &Candidates,
    ) -> Result<super::Workspace> {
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
            Some(snapshot.map_data(|id, ()| {
                let mut data = previous.remove(&id).unwrap_or_default();
                // Absence is authoritative, including after clear, expiry
                // or restoring with resume disabled.
                // An edit queued while confirmation was being written can
                // still carry the old record. Never resurrect a consumed ID.
                data.resume = candidates
                    .get(&id)
                    .filter(|record| {
                        data.last_attempt
                            .as_ref()
                            .is_none_or(|attempt| attempt.record_id != record.record_id)
                    })
                    .map(|resume| (**resume).clone());
                data
            }))
        } else {
            next.shutdown_state = ShutdownState::Deleted;
            None
        };
        Ok(next)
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
                candidates: Candidates::new(),
                ack: None,
            })
        };
        tx.send(Save {
            layout: None,
            candidates: Candidates::new(),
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
    fn report_acknowledgement_reopens_the_queue_and_wakes_on_success_and_failure() {
        use crate::session_server::SessionKey;
        let status = Status::default();
        let (tx, rx) = mpsc::channel();
        let wake = Wake::new(
            SessionKey {
                name: "report".into(),
                id: 7,
            },
            tx,
        );
        assert!(status.wake.set(wake).is_ok());
        for result in [Ok(()), Err(anyhow::anyhow!("injected error"))] {
            status.report_pending.store(true, Ordering::Release);
            Ack::Report.finish(result, &status);
            let ready = rx.try_recv().unwrap();
            ready.drain(|key| {
                assert_eq!(key.id, 7);
                assert!(!status.report_pending.load(Ordering::Acquire));
            });
        }
    }

    #[test]
    fn continuous_changes_keep_one_deadline_and_end_at_the_first_urgent_save() {
        let delayed = || Save {
            layout: None,
            candidates: Candidates::new(),
            ack: None,
        };
        let (tx, rx) = mpsc::channel();
        let mut stream = [
            delayed(),
            delayed(),
            Save {
                layout: None,
                candidates: Candidates::new(),
                ack: Some(Ack::Caller(tx)),
            },
        ]
        .into_iter();
        let mut first = None;
        let last = coalesce(delayed(), |deadline| {
            assert_eq!(*first.get_or_insert(deadline), deadline);
            Some(stream.next().expect("must stop at urgent save"))
        });
        last.ack.unwrap().finish(Ok(()), &Status::default());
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
                candidates: Candidates::new(),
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
