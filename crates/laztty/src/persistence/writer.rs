//! Exactly one worker owns the lease. The session enqueues complete logical
//! layouts and candidate sets together in mutation order. The worker retains
//! other per-pane metadata for surviving pane IDs.
use super::{
    Candidates, Lease,
    model::{Claim, Outcome, ShutdownState},
};
use crate::output_wake::Wake;
use anyhow::{Context, Result, ensure};
use laztty_session::MuxSnapshot;
use laztty_session::PaneId;
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::mpsc::{self, Receiver, Sender},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

mod status;
use status::Report;

type Layout = MuxSnapshot<()>;
const COALESCE: Duration = Duration::from_millis(250);
// Keep a closed session reserved through short outages. Once these retries
// are spent, retain the last confirmed generation and release the session.
const DELETE_RETRIES: usize = 4;

struct Save {
    layout: Option<Layout>,
    candidates: Candidates,
    ack: Option<Ack>,
}

impl Save {
    fn finish(self, result: Result<()>) {
        if let Some(ack) = self.ack {
            ack.finish(result);
        }
    }
}

enum Ack {
    Caller(Sender<Result<()>>),
    Report(Report),
    Decision(PaneId, Outcome, Sender<Result<()>>),
    Clean(Sender<Result<()>>, bool),
}

impl Ack {
    fn finish(self, result: Result<()>) {
        match self {
            Self::Caller(tx) | Self::Decision(_, _, tx) | Self::Clean(tx, _) => {
                let _ = tx.send(result);
            }
            Self::Report(report) => drop(report),
        }
    }
}

#[derive(Default)]
struct Status {
    deleted: AtomicBool,
    clean: AtomicBool,
    report_pending: AtomicBool,
    stopped: AtomicBool,
    wake: OnceLock<Wake>,
    #[cfg(test)]
    pause: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    #[cfg(test)]
    panic_in_save: AtomicBool,
    #[cfg(test)]
    stop_worker: AtomicBool,
    #[cfg(test)]
    failed: std::sync::atomic::AtomicUsize,
}

impl Status {
    #[cfg(test)]
    fn before_save(&self, save: &Save) {
        assert!(
            !self.panic_in_save.swap(false, Ordering::AcqRel),
            "injected save panic"
        );
        if matches!(save.ack, Some(Ack::Decision(..)))
            && let Some((entered, wait)) = self.pause.lock().unwrap().take()
        {
            let _ = entered.send(());
            let _ = wait.recv_timeout(Duration::from_secs(20));
        }
    }
}

pub(crate) struct Writer {
    was_clean: bool,
    recovered: Candidates,
    tx: Mutex<Option<Sender<Save>>>,
    worker: Option<thread::JoinHandle<()>>,
    status: Arc<Status>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Dropping an unpublished session must synchronously release its name.
        drop(crate::lock_or_recover(&self.tx).take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) struct Pending(Option<Receiver<Result<()>>>);

impl Pending {
    pub(crate) fn wait_until(self, deadline: Instant) -> Result<()> {
        self.0
            .context("missing shutdown confirmation")?
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("workspace shutdown not confirmed before deadline")?
    }

    pub(crate) fn wait(self) -> Result<()> {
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
                // A terminal panic releases the lease and queue before waking the server.
                if catch_unwind(AssertUnwindSafe(|| run(lease, rx, &shared))).is_err() {
                    tracing::error!(
                        "workspace writer stopped unexpectedly; retaining the last confirmed save"
                    );
                    shared.record_exit(false);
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

    pub(crate) fn take_candidates(&mut self) -> Candidates {
        std::mem::take(&mut self.recovered)
    }

    pub(crate) fn was_clean(&self) -> bool {
        self.was_clean
    }

    pub(crate) fn notify_on_deletion(&self, wake: Wake) {
        let _ = self.status.wake.set(wake);
    }

    // A poisoned session is an abnormal stop, never an explicit deletion.
    // Disconnect the queue so stale attachments cannot publish a tombstone.
    pub(crate) fn abandon(&self) {
        drop(crate::lock_or_recover(&self.tx).take());
        self.status.notify();
    }

    pub(crate) fn abandoned(&self) -> bool {
        self.status.stopped.load(Ordering::Acquire) || crate::lock_or_recover(&self.tx).is_none()
    }

    #[cfg(test)]
    pub(crate) fn panic_next(&self, stop_worker: bool) {
        let flag = if stop_worker {
            &self.status.stop_worker
        } else {
            &self.status.panic_in_save
        };
        flag.store(true, Ordering::Release);
    }

    pub(crate) fn deleted(&self) -> bool {
        self.status.deleted.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn failures(&self) -> usize {
        self.status.failed.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn save(&self, layout: Option<Layout>, urgent: bool) -> Result<Pending> {
        self.save_with_candidates(layout, urgent, Candidates::new())
    }

    // Called under Live by the session's output consumer. While one report
    // is being written, leave the policy dirty. Its acknowledgement wakes
    // the consumer to snapshot the latest value, including a possible clear.
    pub(crate) fn report_pending(&self) -> bool {
        self.status.report_pending.load(Ordering::Acquire)
    }

    pub(crate) fn save_report(&self, layout: Layout, candidates: Candidates) -> Result<()> {
        self.enqueue(Save {
            layout: Some(layout),
            candidates,
            ack: Some(Ack::Report(Report::new(&self.status))),
        })
    }

    pub(crate) fn save_with_candidates(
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
    pub(crate) fn pause_choice(&self) -> (Receiver<()>, Sender<()>) {
        let (entered, ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        *self.status.pause.lock().unwrap() = Some((entered, wait));
        (ready, resume)
    }

    pub(crate) fn discard(
        &self,
        layout: Layout,
        candidates: Candidates,
        pane: PaneId,
    ) -> Result<Pending> {
        self.decision(layout, candidates, pane, Outcome::Skipped)
    }

    pub(crate) fn claim(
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

    pub(crate) fn clean(&self) -> bool {
        self.status.clean.load(Ordering::Acquire)
    }

    pub(crate) fn shutdown(&self, layout: Layout, candidates: Candidates) -> Result<Pending> {
        self.seal(layout, candidates, false)
    }

    pub(crate) fn seal(
        &self,
        layout: Layout,
        candidates: Candidates,
        may_retry: bool,
    ) -> Result<Pending> {
        let (tx, rx) = mpsc::channel();
        self.enqueue(Save {
            layout: Some(layout),
            candidates,
            ack: Some(Ack::Clean(tx, may_retry)),
        })?;
        Ok(Pending(Some(rx)))
    }

    fn enqueue(&self, save: Save) -> Result<()> {
        crate::lock_or_recover(&self.tx)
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

// A new snapshot or deletion supersedes a failed layout. Only another
// deletion may supersede a failed deletion. Late writes neither consume
// retries nor extend the deadline, even under a continuous stream.
fn next_save(rx: &Receiver<Save>, failed: Option<Save>, delay: Duration) -> Option<(Save, bool)> {
    let Some(failed) = failed else {
        return rx.recv().ok().map(|save| (save, false));
    };
    let deadline = Instant::now() + delay;
    let mut remaining = delay;
    loop {
        match rx.recv_timeout(remaining) {
            Ok(newer) if failed.layout.is_none() && newer.layout.is_some() => {
                if let Some(ack) = newer.ack {
                    ack.finish(Err(anyhow::anyhow!("workspace deletion pending")));
                }
                remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Some((failed, true));
                }
            }
            Ok(newer) => return Some((newer, false)),
            Err(mpsc::RecvTimeoutError::Timeout) => return Some((failed, true)),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

enum Phase {
    Unpublished,
    Published,
    Deleting(usize),
    Shutdown(bool),
}

impl Phase {
    fn rejects_after_failed_seal(&self, save: &Save) -> bool {
        matches!(self, Self::Shutdown(true)) && !matches!(save.ack, Some(Ack::Clean(_, _)))
    }

    fn keeps_failed_seal(&self, result: &Result<()>) -> bool {
        matches!(self, Self::Shutdown(true)) && result.is_err()
    }

    fn begin(&mut self, save: &Save) {
        if let Some(Ack::Clean(_, may_retry)) = &save.ack {
            *self = Self::Shutdown(*may_retry);
        } else if save.layout.is_none() && !matches!(self, Self::Deleting(_)) {
            // An unpublished writer can already own a saved workspace.
            // A deletion must retire that binding even as its first request.
            *self = Self::Deleting(DELETE_RETRIES);
        }
    }

    fn retry(&mut self, lease: &Lease, save: &Save, error: &anyhow::Error, retrying: bool) -> bool {
        match self {
            // Never advance the generation after save_initial fails.
            Self::Unpublished | Self::Shutdown(_) | Self::Deleting(0) => false,
            Self::Published => {
                (!retrying || super::disk::should_retry(error)) && lease.can_retry(save)
            }
            Self::Deleting(left) => {
                *left -= 1;
                true
            }
        }
    }
}

fn run(mut lease: Lease, rx: Receiver<Save>, status: &Status) {
    // Keep both the exclusive lease and the queue across an interrupted
    // worker loop. Restart once, without replaying a claim or clean barrier.
    let mut phase = Phase::Unpublished;
    let finished = match catch_unwind(AssertUnwindSafe(|| {
        serve(&mut lease, &rx, status, &mut phase)
    })) {
        Ok(finished) => finished,
        Err(panic) if matches!(phase, Phase::Shutdown(_)) => resume_unwind(panic),
        Err(_) => {
            tracing::error!("workspace writer interrupted");
            status.notify();
            serve(&mut lease, &rx, status, &mut phase)
        }
    };
    // A disconnected attachment may keep Session alive. Release the lock
    // before reporting completion so it cannot strand the name.
    drop(lease);
    let Some((ack, result)) = finished else {
        return;
    };
    if matches!(phase, Phase::Shutdown(_)) {
        status.clean.store(result.is_ok(), Ordering::Release);
    } else {
        status.record_exit(result.is_ok());
    }
    drop(rx);
    if let Some(ack) = ack {
        ack.finish(result);
    }
}

/// Enforce the terminal save barrier, independent of the ordinary write
/// queue, coalescing and retry policy. A failed explicit seal remains parked
/// here until another seal arrives; late reports never advance the epoch.
fn perform_write(
    lease: &mut Lease,
    status: &Status,
    phase: &mut Phase,
    save: Save,
) -> Option<(Save, Result<()>)> {
    #[cfg(not(test))]
    let _ = status;
    if phase.rejects_after_failed_seal(&save) {
        save.finish(Err(anyhow::anyhow!(
            "workspace is frozen pending another save"
        )));
        return None;
    }
    phase.begin(&save);
    #[cfg(test)]
    assert!(
        !status.stop_worker.swap(false, Ordering::AcqRel),
        "injected writer exit"
    );
    let result = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        status.before_save(&save);
        lease.save_layout(&save)
    }))
    .unwrap_or_else(|_| Err(anyhow::anyhow!("workspace save interrupted")));
    if phase.keeps_failed_seal(&result) {
        save.finish(result);
        return None;
    }
    Some((save, result))
}

fn serve(
    lease: &mut Lease,
    rx: &Receiver<Save>,
    status: &Status,
    phase: &mut Phase,
) -> Option<(Option<Ack>, Result<()>)> {
    // A natural exit has no caller to repeat an interrupted deletion.
    let mut retry = matches!(phase, Phase::Deleting(_)).then(|| Save {
        layout: None,
        candidates: Candidates::new(),
        ack: None,
    });
    let mut delay = COALESCE;
    while let Some((mut save, retrying)) = next_save(rx, retry.take(), delay) {
        if !retrying {
            save = coalesce(save, |deadline| {
                let remaining = deadline.checked_duration_since(Instant::now())?;
                rx.recv_timeout(remaining).ok()
            });
        }
        let Some((mut save, result)) = perform_write(lease, status, phase, save) else {
            continue;
        };
        if matches!(phase, Phase::Shutdown(_)) || (result.is_ok() && save.layout.is_none()) {
            return Some((save.ack, result));
        }
        let Err(error) = result else {
            *phase = Phase::Published;
            if let Some(ack) = save.ack {
                ack.finish(Ok(()));
            }
            continue;
        };
        #[cfg(test)]
        status.failed.fetch_add(1, Ordering::Release);
        let reschedule = phase.retry(lease, &save, &error, retrying);
        if !reschedule && save.layout.is_none() {
            tracing::error!(workspace = %lease.state.name,
                "workspace deletion failed; retaining the last confirmed save: {error:#}");
            return Some((
                save.ack,
                Err(error.context("workspace deletion failed; last confirmed save retained")),
            ));
        }
        delay = if retrying {
            (delay * 2).min(Duration::from_secs(5))
        } else {
            COALESCE
        };
        tracing::error!("workspace save failed: {error:#}");
        if let Some(ack) = save.ack.take() {
            ack.finish(Err(error.context(
                "workspace save unconfirmed; in-memory changes may already apply",
            )));
        }
        if reschedule {
            retry = Some(save);
        }
    }
    None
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

    fn save_layout(&mut self, save: &Save) -> Result<()> {
        let mut next = self.merge_layout(save.layout.clone(), &save.candidates)?;
        // A decision is a one-shot operation. On error the acknowledgement is
        // taken before retry, so a delayed retry only saves the original tree.
        if let Some(Ack::Decision(pane, outcome, _)) = &save.ack {
            next.decide(self.decision(save, *pane)?, *outcome)?;
        } else if matches!(save.ack, Some(Ack::Clean(_, _))) {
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
    fn deletion_retry_rejects_late_layout_decision_report_and_clean_without_losing_its_deadline() {
        let status = Arc::new(Status::default());
        let (tx, rx) = mpsc::channel();
        let (ack, replies) = mpsc::channel();
        let deletion = || Save {
            layout: None,
            candidates: Candidates::new(),
            ack: None,
        };
        for reply in [
            Ack::Caller(ack.clone()),
            Ack::Decision(0, Outcome::Claimed, ack.clone()),
            Ack::Report(Report::new(&status)),
            Ack::Clean(ack, false),
        ] {
            tx.send(Save {
                layout: Some(super::super::tests::layout(())),
                candidates: Candidates::new(),
                ack: Some(reply),
            })
            .unwrap();
        }
        tx.send(deletion()).unwrap();
        // An expired deadline must win even while late writes are queued.
        let (retry, retrying) = next_save(&rx, Some(deletion()), Duration::ZERO).unwrap();
        assert!(retrying && retry.layout.is_none());
        let (next, retrying) = next_save(&rx, Some(retry), Duration::from_secs(15)).unwrap();
        assert!(!retrying && next.layout.is_none());
        for _ in 0..3 {
            let error = replies.try_recv().unwrap().unwrap_err();
            assert!(error.to_string().contains("deletion pending"));
        }
        assert!(!status.report_pending.load(Ordering::Acquire));
    }

    #[test]
    fn deletion_as_the_first_request_retries_without_an_initial_layout_save() {
        let root = tempfile::tempdir().unwrap();
        let store = super::super::Store::isolated(root.path().join("v1")).unwrap();
        let lease = super::super::tests::start(&store);
        let before = lease.state.clone();
        let writer = Writer::start(lease).unwrap();
        let (tx, rx) = mpsc::channel();
        writer.notify_on_deletion(Wake::new(
            crate::output_wake::SessionKey {
                name: before.name.as_str().into(),
                id: 1,
            },
            tx,
        ));
        writer.panic_next(false);
        assert!(writer.save(None, true).unwrap().wait().is_err());
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(writer.deleted());
        let deleted = store.saved(&before.name);
        assert_eq!(deleted.shutdown_state, ShutdownState::Deleted);
        assert_eq!(deleted.saved_generation, before.saved_generation + 1);
        assert!(deleted.layout.is_none());
    }

    #[test]
    fn second_worker_panic_signals_abandonment_and_retains_the_last_save() {
        let root = tempfile::tempdir().unwrap();
        let store = super::super::Store::isolated(root.path().join("v1")).unwrap();
        let writer = store.create("twice").unwrap();
        let save = || {
            writer
                .save(Some(super::super::tests::layout(())), true)
                .unwrap()
                .wait()
        };
        save().unwrap();
        let before = store.saved("twice");
        let (tx, rx) = mpsc::channel();
        writer.notify_on_deletion(Wake::new(
            crate::output_wake::SessionKey {
                name: "twice".into(),
                id: 1,
            },
            tx,
        ));
        for stopped in [false, true] {
            writer.panic_next(true);
            assert!(save().is_err());
            let wake = rx.recv_timeout(Duration::from_secs(15)).unwrap();
            wake.drain(|_| assert_eq!(writer.abandoned(), stopped));
        }
        assert!(writer.save(None, true).is_err());
        assert!(!writer.deleted());
        assert_eq!(store.saved("twice"), before);
    }

    #[test]
    fn report_acknowledgement_reopens_the_queue_and_wakes_on_success_and_failure() {
        use crate::output_wake::SessionKey;
        let status = Arc::new(Status::default());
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
            Ack::Report(Report::new(&status)).finish(result);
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
        last.ack.unwrap().finish(Ok(()));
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
        run(lease, rx, &Status::default());
        let saved = store.saved("batch");
        assert_eq!(saved.saved_generation, 1);
        assert_eq!(saved.layout.unwrap().next_pane_id, 3);
    }
}
