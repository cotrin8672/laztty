//! One launcher per restored session, woken by changes to the visible tabs.
//! No process creation or filesystem checks while holding the Live lock.
use super::{Arc, BTreeMap, DormantState, Live, PaneId, PaneKind, PaneSlot, Result, Session};
use crate::session_server::launch::{PreparedShell, StartedShell};
use crate::session_server::persistence::{Candidates, Writer};
use anyhow::{Context, ensure};
use std::sync::MutexGuard;
use std::{sync::mpsc, thread};

#[cfg(test)]
pub(super) mod tests;

pub(super) enum Decision {
    // A claim, discard or cancelled preparation still owns this pane.
    Reserved,
    Preparing(Option<u64>),
}

#[derive(Default)]
pub(super) struct Recovery {
    pub(super) candidates: Candidates,
    pub(super) decisions: BTreeMap<PaneId, Decision>,
    pub(super) pending: BTreeMap<PaneId, (PaneKind, DormantState)>,
    wake: Option<mpsc::SyncSender<()>>,
}

impl Recovery {
    pub(super) fn new(writer: Option<&mut Writer>, keep_candidates: bool) -> Self {
        // The first acknowledged snapshot invalidates all old records in off mode.
        let mut candidates = writer.map(Writer::take_candidates).unwrap_or_default();
        if !keep_candidates {
            candidates.clear();
        }
        Self {
            candidates,
            ..Self::default()
        }
    }

    pub(super) fn register(&mut self, pane: PaneId, kind: PaneKind) {
        let state = match kind {
            PaneKind::Local if self.candidates.contains_key(&pane) => DormantState::ResumePending,
            PaneKind::Local => DormantState::Waiting,
            PaneKind::SshPlaceholder => DormantState::SshPlaceholder,
        };
        self.pending.insert(pane, (kind, state));
    }

    pub(super) fn state_for_view(&self, pane: PaneId, view: u64) -> DormantState {
        if let Some(Decision::Preparing(Some(owner))) = self.decisions.get(&pane)
            && *owner != view
        {
            return DormantState::Starting;
        }
        self.state(pane)
    }

    pub(super) fn state(&self, pane: PaneId) -> DormantState {
        if matches!(self.decisions.get(&pane), Some(Decision::Preparing(_))) {
            return DormantState::PreparingShell;
        }
        self.pending
            .get(&pane)
            .map(|entry| entry.1)
            .unwrap_or_default()
    }

    // Only an explicit selection retries a failed start or opts out of SSH.
    pub(super) fn select(&mut self, pane: PaneId) {
        if let Some((_, state)) = self.pending.get_mut(&pane)
            && matches!(state, DormantState::Failed | DormantState::SshPlaceholder)
        {
            *state = DormantState::Waiting;
        }
    }
}

impl Live {
    pub(super) fn candidates(&self) -> Candidates {
        let mut candidates = self.launch.resume_policy().candidates();
        // A worker may already have started a child outside the lock. Only
        // publish its reports once that exact slot owns a running terminal.
        candidates.retain(|&pane, _| matches!(self.mux.session(pane), Some(PaneSlot::Running(_))));
        self.preserve_jobs(&mut candidates);
        if let Some(recovery) = &self.recovery {
            candidates.extend(recovery.candidates.clone());
        }
        candidates
    }

    pub(super) fn preserve_jobs(&self, candidates: &mut Candidates) {
        use crate::session_server::persistence::OwnerKind;
        for &id in &self.programs.jobs {
            if let Some(record) = candidates.get_mut(&id)
                && record.owner_kind == OwnerKind::Root
            {
                // Direct fallback is still a Job on subsequent recoveries.
                // Its new root relationship cannot authorize auto-resume.
                let record = Arc::make_mut(record);
                record.owner_kind = OwnerKind::Job;
                record.verification_summary.relationship =
                    crate::session_server::persistence::Relationship::Other;
                record.confirm = true;
            }
        }
    }

    pub(super) fn forget_pending(&mut self, pane: PaneId) {
        self.programs.forget(pane);
        if let Some(recovery) = &mut self.recovery {
            recovery.pending.remove(&pane);
            recovery.decisions.remove(&pane);
            recovery.candidates.remove(&pane);
            if recovery.pending.is_empty() && self.programs.jobs.is_empty() {
                self.recovery = None;
            }
        }
    }

    pub(super) fn request_visible(&self) {
        if let Some(tx) = self.recovery.as_ref().and_then(|r| r.wake.as_ref()) {
            let _ = tx.try_send(());
        }
    }

    // Recompute visibility before every launch. Two views of the same tab
    // must never launch two children for one slot.
    fn next_shell(&mut self) -> Option<(PaneId, PreparedShell)> {
        let recovery = self.recovery.as_mut()?;
        let (&pane, (kind, state)) = recovery.pending.iter_mut().find(|(id, (_, state))| {
            *state == DormantState::Waiting
                && self
                    .mux
                    .tab_for_pane(**id)
                    .is_some_and(|tab| self.views.values().any(|view| view.location.tab == tab))
        })?;
        let cwd = match kind {
            PaneKind::Local => self.mux.directory(pane)?,
            PaneKind::SshPlaceholder => self.launch.directory.clone(),
        };
        let rect = self.mux.pane_rect(pane)?;
        let geometry = self.geometry.pane((rect.w.max(2), rect.h.max(1)));
        *state = DormantState::Starting;
        self.changed();
        Some((pane, self.launch.prepare_shell(pane, cwd, geometry)))
    }
}

impl Session {
    pub(in crate::session_server) fn has_pending_program(&self) -> bool {
        self.lock_live()
            .as_ref()
            .and_then(|live| live.recovery.as_ref())
            .is_some_and(|r| {
                r.pending
                    .values()
                    .any(|(_, state)| *state == DormantState::ResumePending)
            })
    }

    // Keep the candidate in all ordinary snapshots until the writer confirms
    // the discard. Concurrent edits cannot publish a speculative removal.
    pub(super) fn use_shell(
        &self,
        mut guard: MutexGuard<'_, Option<Live>>,
        id: u64,
        layout: Option<u64>,
        pane: PaneId,
    ) -> Result<()> {
        let live = guard.as_mut().context("session has ended")?;
        ensure!(
            layout == Some(live.layout_revision),
            "session layout has changed"
        );
        let view = live.views.get(&id).context("attachment has ended")?;
        ensure!(
            live.mux.tab_for_pane(pane) == Some(view.location.tab),
            "pane is not visible"
        );
        ensure!(
            live.recovery.as_ref().is_some_and(
                |r| r.candidates.contains_key(&pane) && !r.decisions.contains_key(&pane)
            ),
            "no pending program for this pane"
        );
        live.focus_pane(id, pane)?;
        let writer = self.writer.as_ref().context("missing workspace writer")?;
        let layout = live
            .mux
            .snapshot((live.last.tab, live.last.pane), |_, _| ());
        let pending = writer.discard(layout, live.candidates(), pane)?;
        live.recovery
            .as_mut()
            .expect("pending program")
            .decisions
            .insert(pane, Decision::Reserved);
        drop(guard);
        self.finish_choice(pane, pending.wait())
    }

    fn finish_choice(&self, pane: PaneId, result: Result<()>) -> Result<()> {
        let mut guard = self.lock_live();
        let Some(live) = guard.as_mut() else {
            return result;
        };
        let Some(recovery) = live.recovery.as_mut() else {
            return result;
        };
        if recovery.state(pane) != DormantState::ResumePending {
            return result;
        }
        recovery.decisions.remove(&pane);
        if result.is_ok() {
            live.programs.forget(pane);
            recovery.candidates.remove(&pane);
            recovery
                .pending
                .insert(pane, (PaneKind::Local, DormantState::Waiting));
            live.changed();
            live.request_visible();
        }
        result
    }

    #[cfg(test)]
    pub(in crate::session_server) fn pause_choice(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        self.writer.as_ref().unwrap().pause_choice()
    }

    #[cfg(test)]
    pub(in crate::session_server) fn ended_for_test(&self) -> bool {
        self.lock_live().is_none()
    }

    #[cfg(test)]
    pub(in crate::session_server) fn shell_starts_for_test(&self) -> usize {
        self.shell_starts.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn prepare_recovery(self: &Arc<Self>) -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        let weak = Arc::downgrade(self);
        thread::Builder::new()
            .name("workspace shell".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    while let Some(session) = weak.upgrade() {
                        if session.frozen() {
                            break;
                        }
                        if session.try_automatic() {
                            continue;
                        }
                        let Some((pane, shell)) =
                            session.lock_live().as_mut().and_then(Live::next_shell)
                        else {
                            break;
                        };
                        #[cfg(test)]
                        session
                            .shell_starts
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        session.launch_shell(pane, move || shell.start());
                    }
                }
            })?;
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        live.recovery
            .as_mut()
            .context("missing recovery layout")?
            .wake = Some(tx);
        Ok(())
    }

    pub(crate) fn start_visible(&self) {
        if let Some(live) = self.lock_live().as_ref() {
            live.request_visible();
        }
    }

    #[cfg(test)]
    pub(in crate::session_server) fn panic_next_launch(&self) {
        self.lock_live().as_ref().unwrap().launch.panic_next_shell();
    }

    pub(super) fn attempt_launch<T>(start: impl FnOnce() -> Result<T>) -> Result<T> {
        // Only the launch owns the attempt. There is no live session lock
        // across this boundary and no partially started shell is reused.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(start))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("recovery launch panicked")))
    }

    fn launch_shell(&self, pane: PaneId, start: impl FnOnce() -> Result<StartedShell>) {
        self.complete_shell(pane, Self::attempt_launch(start));
    }

    pub(super) fn complete_shell(&self, pane: PaneId, result: Result<StartedShell>) {
        let mut guard = self.lock_live();
        let Some(live) = guard.as_mut() else {
            return;
        };
        let Some(recovery) = &mut live.recovery else {
            return;
        };
        // The worker holds this particular Session, not a name. Pane IDs
        // cannot be reused and only one attempt per pane can be in flight.
        let Some(&(kind, state)) = recovery.pending.get(&pane) else {
            return;
        };
        if state != DormantState::Starting {
            return;
        }
        let Some(rect) = live.mux.pane_rect(pane) else {
            return;
        };
        let fail = |live: &mut Live, error: anyhow::Error| {
            live.programs.jobs.remove(&pane);
            tracing::warn!(pane, "cannot start recovery shell: {error:#}");
            if let Some(recovery) = &mut live.recovery {
                recovery.pending.insert(pane, (kind, DormantState::Failed));
            }
            live.changed();
            live.launch.notify_ready();
        };
        let (terminal, program, source, cwd) = match result {
            Ok(started) => started,
            Err(error) => return fail(live, error),
        };
        let (w, h) = live.geometry.cell_px;
        terminal.set_cell_size(w, h);
        if let Err(error) = terminal.resize(rect.w.max(2), rect.h.max(1)) {
            fail(live, error);
            drop(guard);
            return;
        }
        if live
            .views
            .values()
            .any(|view| view.location.pane == pane && view.input.focused_on(pane))
        {
            let _ = terminal.focus(true);
        }
        let changed =
            kind == PaneKind::SshPlaceholder || live.mux.directory(pane).as_ref() != Some(&cwd);
        let previous = live.mux.replace_pane_session(
            pane,
            PaneSlot::Running(Box::new(terminal)),
            cwd,
            program,
        );
        debug_assert!(matches!(previous, Some(PaneSlot::Dormant)));
        source.bind(pane, &mut live.launch.surfaces);
        live.forget_pending(pane);
        // The same slot is now interactive. Its bounds and the other panes'
        // input targets have not changed.
        live.changed();
        live.launch.notify_ready();
        // Early output from a newly started shell may have been drained
        // while its slot was still dormant and excluded from snapshots.
        let early_report = live.launch.resume_policy().candidates().contains_key(&pane);
        if (changed || early_report)
            && let Err(error) = self.save_layout(guard, true)
        {
            tracing::error!("save restored shell directory: {error:#}");
        }
    }
}
