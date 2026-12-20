//! Query-end-session only sets the gate. No waiting for a worker or a
//! currently running command on the Windows query path.
use super::{Live, PaneSlot, Session, lock_or_recover};
use crate::persistence::Candidates;
use anyhow::{Result, bail, ensure};
use std::{
    sync::{TryLockError, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

impl Session {
    pub(in crate::session_server) fn freeze(&self) {
        let mut records = lock_or_recover(&self.frozen_records);
        if !self.frozen.swap(true, Ordering::AcqRel) {
            *records = Some(self.active_policy.candidates());
        }
    }

    pub(in crate::session_server) fn thaw(&self) {
        let mut records = lock_or_recover(&self.frozen_records);
        if self.writer.as_ref().is_some_and(|writer| writer.clean()) {
            return;
        }
        if self.frozen.swap(false, Ordering::AcqRel) {
            *records = None;
            drop(records);
            self.wake.ready();
            self.start_visible();
        }
    }

    #[cfg(test)]
    pub(in crate::session_server) fn seed_exit_candidate(
        &self,
        pane: laztty_session::PaneId,
        candidate: std::sync::Arc<crate::persistence::Resume>,
    ) {
        self.freeze();
        lock_or_recover(&self.frozen_records)
            .as_mut()
            .unwrap()
            .insert(pane, candidate);
    }

    #[cfg(test)]
    pub(in crate::session_server) fn lock_live_for_exit_test(&self, run: impl FnOnce()) {
        let guard = self.lock_live();
        assert!(guard.is_some(), "the fixture session stopped");
        run();
    }

    fn shutdown_candidates(&self, live: &Live) -> Candidates {
        // Child exits and reports after the query cannot clear, replace or
        // introduce a running program. Dormant choices remain owned by Live.
        let running = |id| matches!(live.mux.session(id), Some(PaneSlot::Running(_)));
        let mut candidates = live.candidates();
        candidates.retain(|&id, _| !running(id));
        if let Some(records) = lock_or_recover(&self.frozen_records).as_ref() {
            for (&id, record) in records {
                if running(id) {
                    candidates.insert(id, record.clone());
                }
            }
        }
        live.preserve_jobs(&mut candidates);
        candidates
    }

    /// Drop terminals and wake attached views after a successful save. An
    /// ordinary close would mark this workspace deleted in the writer.
    pub(in crate::session_server) fn release_saved(&self) {
        let live = self.lock_live().take();
        if let Some(live) = live {
            live.wake_all();
        }
    }

    pub(in crate::session_server) fn shutdown(&self, deadline: Instant) -> Result<()> {
        self.seal(deadline, false)
    }

    pub(in crate::session_server) fn seal(&self, deadline: Instant, may_retry: bool) -> Result<()> {
        self.freeze();
        let Some(writer) = &self.writer else {
            return Ok(());
        };
        let pending = loop {
            if writer.clean() || writer.deleted() {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "workspace shutdown deadline expired"
            );
            let guard = match self.live.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::WouldBlock) => {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(TryLockError::Poisoned(_)) => bail!("cannot save an interrupted session"),
            };
            if let Some(live) = guard.as_ref() {
                let layout = live
                    .mux
                    .snapshot((live.last.tab, live.last.pane), |_, _| ());
                let candidates = self.shutdown_candidates(live);
                break if may_retry {
                    writer.seal(layout, candidates, true)?
                } else {
                    writer.shutdown(layout, candidates)?
                };
            }
            // A close took Live before the freeze. Never reinterpret it as
            // a clean workspace. Let its durable deletion finish instead.
            drop(guard);
            ensure!(!writer.abandoned(), "abnormal session stop");
            thread::sleep(Duration::from_millis(1));
        };
        pending.wait_until(deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_server::{
        persistence::{
            CwdSource, ExitState, OwnerKind, Relationship, Resume, Store, VerificationSummary,
        },
        tests::{Harness, fixture, ready_pid},
    };
    use std::sync::Arc;

    #[test]
    fn query_captures_running_records_once_without_waiting_for_live() {
        let root = tempfile::tempdir().unwrap();
        let mut h = Harness::new();
        h.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
        let mut shell = fixture();
        shell.program_resume = true;
        let mut view = Some(h.server.create("freeze".into(), shell, None).unwrap());
        h.wait(&mut view, ready_pid);
        let id = h.snapshot(&mut view).active;
        let session = h.server.get("freeze").unwrap();
        let guard = session.lock_live();
        session.freeze();
        assert!(
            session
                .shutdown(Instant::now() + Duration::from_millis(15))
                .is_err()
        );
        drop(guard);
        session.thaw();
        assert!(lock_or_recover(&session.frozen_records).is_none());

        // The monitor has retired this child since QUERYENDSESSION. Model
        // its frozen record while the active policy now has no candidate.
        session.freeze();
        let record = Arc::new(Resume {
            record_id: "a".repeat(32),
            confirm: true,
            argv: vec!["app.exe".into()],
            cwd: None,
            cwd_source: CwdSource::Default,
            owner_kind: OwnerKind::Job,
            reported_at: 1,
            exit_state: ExitState::ExitPending,
            verification_summary: VerificationSummary {
                image: "C:/app.exe".into(),
                relationship: Relationship::DirectShellChild,
            },
        });
        lock_or_recover(&session.frozen_records)
            .as_mut()
            .unwrap()
            .insert(id, record.clone());
        assert!(session.active_policy.candidates().is_empty());
        session
            .shutdown(Instant::now() + Duration::from_secs(15))
            .unwrap();
        let saved = h.server.store.as_ref().unwrap().saved("freeze");
        let pane = &saved.layout.unwrap().panes[0];
        assert_eq!(pane.id, id);
        assert_eq!(pane.data.resume.as_ref(), Some(record.as_ref()));
    }
}
