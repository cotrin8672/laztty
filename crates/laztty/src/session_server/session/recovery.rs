//! One launcher per restored session, woken by changes to the visible tabs.
//! No process creation or filesystem checks while holding the Live lock.
use super::{Arc, BTreeMap, DormantState, Live, PaneId, PaneKind, PaneSlot, Result, Session};
use crate::session_server::launch::{PreparedShell, StartedShell};
use anyhow::Context;
use std::{sync::mpsc, thread};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Recovery {
    pending: BTreeMap<PaneId, (PaneKind, DormantState)>,
    wake: Option<mpsc::SyncSender<()>>,
}

impl Recovery {
    pub(super) fn register(&mut self, pane: PaneId, kind: PaneKind) {
        let state = match kind {
            PaneKind::Local => DormantState::Waiting,
            PaneKind::SshPlaceholder => DormantState::SshPlaceholder,
        };
        self.pending.insert(pane, (kind, state));
    }

    pub(super) fn state(&self, pane: PaneId) -> DormantState {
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
    pub(super) fn forget_pending(&mut self, pane: PaneId) {
        if let Some(recovery) = &mut self.recovery {
            recovery.pending.remove(&pane);
            if recovery.pending.is_empty() {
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
    pub(crate) fn prepare_recovery(self: &Arc<Self>) -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        let weak = Arc::downgrade(self);
        thread::Builder::new()
            .name("workspace shell".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    while let Some(session) = weak.upgrade() {
                        let Some((pane, shell)) =
                            session.lock_live().as_mut().and_then(Live::next_shell)
                        else {
                            break;
                        };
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

    fn launch_shell(&self, pane: PaneId, start: impl FnOnce() -> Result<StartedShell>) {
        // Only the launch owns the attempt. There is no live session lock
        // across this boundary and no partially started shell is reused.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(start))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("recovery shell launch panicked")));
        self.complete_shell(pane, result);
    }

    fn complete_shell(&self, pane: PaneId, result: Result<StartedShell>) {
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
        source.bind(pane);
        live.forget_pending(pane);
        // The same slot is now interactive. Its bounds and the other panes'
        // input targets have not changed.
        live.changed();
        live.launch.notify_ready();
        if changed && let Err(error) = self.save_layout(guard, true) {
            tracing::error!("save restored shell directory: {error:#}");
        }
    }
}
