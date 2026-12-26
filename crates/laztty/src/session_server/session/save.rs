use super::{Command, Live, Session, lock_or_recover};
use crate::persistence::Candidates;
use anyhow::Result;
use laztty_session::{PaneId, TabId};
use std::sync::MutexGuard;

// Window dimensions also advance layout_revision, but only divider changes
// affect the persisted ratios. A close retry must confirm the current tree
// even if the previous request already removed the leaf in memory.
pub(super) struct Before {
    panes: usize,
    last: (TabId, PaneId),
    divider_revision: Option<u64>,
    closing: bool,
}

impl Before {
    pub(super) fn command(live: &Live, command: &Command) -> Self {
        Self {
            panes: live.mux.pane_count(),
            last: (live.last.tab, live.last.pane),
            divider_revision: matches!(
                command,
                Command::Adjust { .. } | Command::AdjustPane { .. }
            )
            .then_some(live.layout_revision),
            closing: matches!(
                command,
                Command::ClosePane(_) | Command::CloseTab { .. } | Command::CloseTabById(_)
            ),
        }
    }

    pub(super) fn urgency(self, live: &Live) -> Option<bool> {
        if self.closing || self.panes != live.mux.pane_count() {
            Some(true)
        } else if self.last != (live.last.tab, live.last.pane)
            || self
                .divider_revision
                .is_some_and(|revision| revision != live.layout_revision)
        {
            Some(false)
        } else {
            None
        }
    }
}

impl Session {
    pub(super) fn save_report(&self, live: &Live) {
        let Some(writer) = &self.writer else { return };
        if writer.report_pending() || !live.launch.resume_policy().take_dirty() {
            return;
        }
        let layout = live
            .mux
            .snapshot((live.last.tab, live.last.pane), |_, _| ());
        if let Err(err) = writer.save_report(layout, live.candidates()) {
            tracing::error!(session = %self.id, "queue program update: {err:#}");
        }
    }

    pub(super) fn enqueue_snapshot(&self, live: Option<&Live>) {
        if let Some(writer) = &self.writer {
            let layout = live.map(|live| {
                live.mux
                    .snapshot((live.last.tab, live.last.pane), |_, _| ())
            });
            let candidates = live
                .map(|live| {
                    live.launch.resume_policy().take_dirty();
                    live.candidates()
                })
                .unwrap_or_default();
            if let Err(err) = writer.save_with_candidates(layout, true, candidates) {
                tracing::error!(session = %self.id,"queue workspace update: {err:#}");
            }
        }
    }

    #[cfg(test)]
    pub(in crate::session_server) fn save_failures(&self) -> usize {
        self.writer.as_ref().unwrap().failures()
    }

    #[cfg(test)]
    pub(in crate::session_server) fn panic_next_save(&self, stop_worker: bool) {
        self.writer.as_ref().unwrap().panic_next(stop_worker);
    }

    // Enqueue under the mutation lock so a later save cannot overtake this one.
    pub(super) fn save_layout(
        &self,
        guard: MutexGuard<'_, Option<Live>>,
        urgent: bool,
    ) -> Result<()> {
        let Some(writer) = &self.writer else {
            return Ok(());
        };
        let live = guard.as_ref().expect("saving a live session");
        let layout = live
            .mux
            .snapshot((live.last.tab, live.last.pane), |_, _| ());
        if urgent {
            live.launch.resume_policy().take_dirty();
        }
        let pending = writer.save_with_candidates(Some(layout), urgent, live.candidates())?;
        drop(guard);
        pending.wait()
    }

    pub fn close(&self) -> Result<()> {
        let guard = self.lock_live();
        anyhow::ensure!(!self.frozen(), "session is shutting down");
        self.finish_close(guard)
    }

    pub(super) fn can_unregister(&self) -> bool {
        self.writer
            .as_ref()
            .is_none_or(|writer| writer.deleted() || writer.abandoned())
    }

    pub(super) fn finish_close(&self, mut guard: MutexGuard<'_, Option<Live>>) -> Result<()> {
        let ended = guard.take();
        drop(guard);
        if let Some(live) = ended {
            live.wake_all();
        }
        let Some(writer) = &self.writer else {
            return Ok(());
        };
        // Concurrent closers share the durable result without holding Live.
        let _closing = lock_or_recover(&self.deletion);
        if writer.deleted() {
            return Ok(());
        }
        let result = writer
            .save_with_candidates(None, true, Candidates::new())
            .and_then(|save| save.wait());
        // A background retry may have committed and closed the queue.
        if writer.deleted() { Ok(()) } else { result }
    }
}
