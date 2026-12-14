use super::{Decision, Live, Plan, Session};
use crate::session_server::{
    PaneSlot,
    persistence::{OwnerKind, Writer},
    session::{DormantState, PaneKind, PaneProgram, lock_or_recover},
};
use crate::session_server::{launch::PreparedShell, shell_job};
use anyhow::{Context, Result, ensure};

impl Session {
    pub(in crate::session_server::session) fn try_automatic(&self) -> bool {
        if !self.active_policy.enabled() || !self.writer.as_ref().is_some_and(Writer::was_clean) {
            return false;
        }
        let mut guard = self.lock_live();
        let Some(live) = guard.as_mut() else {
            return false;
        };
        if live.launch.rules.is_empty() {
            return false;
        }
        let Some((pane, lookup)) = live.recovery.as_ref().and_then(|r| {
            r.candidates.keys().find_map(|&id| {
                if live.programs.checked.contains(&id) || !live.visible(id) {
                    return None;
                }
                Some((id, live.lookup(id)?))
            })
        }) else {
            return false;
        };
        live.programs.checked.insert(pane);
        let rules = live.launch.rules.clone();
        let layout = live.layout_revision;
        drop(guard);
        let resolved = lookup.resolve();
        if resolved.allowed(&lookup, &rules) {
            let plan = Plan {
                pane,
                layout,
                lookup,
                resolved,
            };
            if self.start_plan(None, plan).is_err() {
                tracing::warn!(pane, "could not automatically resume program");
            }
        }
        true
    }

    fn wait_for_hook(
        shell: &PreparedShell,
        plan: &mut Plan,
        active: &dyn Fn() -> bool,
    ) -> Result<Option<shell_job::WaitingJob>> {
        let job = Self::attempt_launch(|| shell_job::prepare(shell, &plan.resolved.cwd, active))?;
        if let Some(waiting) = &job {
            plan.lookup.path.clone_from(&waiting.path);
        }
        Ok(job)
    }

    pub(super) fn prepare_program<J>(
        &self,
        view: Option<u64>,
        plan: &mut Plan,
        wait: impl FnOnce(&PreparedShell, &mut Plan, &dyn Fn() -> bool) -> Result<Option<J>>,
    ) -> Result<Option<(PreparedShell, Option<J>)>> {
        let pane = plan.pane;
        let layout = plan.layout;
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        ensure!(
            !self.frozen() && live.current(view, plan),
            "program request expired"
        );
        let rect = live.mux.pane_rect(pane).context("pane has ended")?;
        let geometry = live.geometry.pane((rect.w.max(2), rect.h.max(1)));
        let shell = live
            .launch
            .prepare_shell(pane, plan.resolved.cwd.clone(), geometry);
        if plan.lookup.record.owner_kind != OwnerKind::Job {
            return Ok(Some((shell, None)));
        }
        let recovery = live.recovery.as_mut().expect("current plan");
        recovery.decisions.insert(pane, Decision::Preparing(view));
        live.changed();
        drop(guard);
        let job = wait(&shell, plan, &|| {
            !self.frozen()
                && self.lock_live().as_ref().is_some_and(|live| {
                    live.recovery
                        .as_ref()
                        .is_some_and(|r| r.state(pane) == DormantState::PreparingShell)
                        && match view {
                            Some(id) => live.selected(id, pane) && live.layout_revision == layout,
                            None => live.visible(pane),
                        }
                })
        });
        let unchanged = plan.resolved.unchanged(&plan.lookup);
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        let recovery = live.recovery.as_mut().context("pane has ended")?;
        let decision = recovery.decisions.remove(&pane).context("pane has ended")?;
        live.changed();
        if matches!(decision, Decision::Reserved) {
            // Cancellation is a successful UI action. Keep the saved record
            // and let the user inspect it again once the worker has stopped.
            return Ok(None);
        }
        let job = job?;
        if !unchanged {
            live.programs.forget(pane);
            live.programs.checked.insert(pane);
            live.programs.paths.insert(pane, plan.lookup.path.clone());
            anyhow::bail!("shell profile changed the executable, review again");
        }
        Ok(Some((shell, job)))
    }

    pub(super) fn start_plan(&self, view: Option<u64>, mut plan: Plan) -> Result<()> {
        let pane = plan.pane;
        ensure!(self.active_policy.enabled(), "program resume is disabled");
        plan.resolved = plan
            .resolved
            .pin_for_launch(&plan.lookup)
            .context("program changed, review again")?;
        let Some((shell, job)) = self.prepare_program(view, &mut plan, Self::wait_for_hook)? else {
            return Ok(());
        };
        let image = plan
            .resolved
            .image
            .as_deref()
            .context("executable unavailable")?;
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        ensure!(
            !self.frozen() && live.current(view, &plan),
            "program request expired"
        );
        let writer = self.writer.as_ref().context("missing workspace writer")?;
        let layout = live
            .mux
            .snapshot((live.last.tab, live.last.pane), |_, _| ());
        let pending = writer.claim(layout, live.candidates(), pane)?;
        live.recovery
            .as_mut()
            .expect("current plan")
            .decisions
            .insert(pane, Decision::Reserved);
        drop(guard);
        let result = pending.wait();
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        let recovery = live.recovery.as_mut().context("pane has ended")?;
        recovery.decisions.remove(&pane).context("pane has ended")?;
        result?;
        // From this point forward this exact record can never be retried.
        recovery.candidates.remove(&pane);
        recovery
            .pending
            .insert(pane, (PaneKind::Local, DormantState::Starting));
        live.programs.forget(pane);
        if job.is_none() && plan.lookup.record.owner_kind == OwnerKind::Job {
            live.programs.jobs.insert(pane);
        }
        live.changed();
        drop(guard);
        if !self.frozen() && plan.resolved.unchanged(&plan.lookup) {
            let argv = plan.lookup.record.argv.clone();
            let result = Self::attempt_launch(|| match job {
                Some(job) => job.start(argv, image),
                None => shell.start_program(argv, image, &plan.resolved.cwd),
            });
            if result.is_ok() {
                self.complete_shell(pane, result);
                return Ok(());
            }
        }
        if let Some(live) = self.lock_live().as_mut() {
            live.queue_shell(pane);
        }
        anyhow::bail!("cannot resume the saved program, using the default shell")
    }
}

impl Live {
    fn queue_shell(&mut self, pane: u64) {
        self.programs.jobs.remove(&pane);
        if let Some(recovery) = &mut self.recovery
            && self.mux.session(pane).is_some()
        {
            recovery.register(pane, PaneKind::Local);
            self.changed();
            self.request_visible();
        }
    }

    pub(in crate::session_server::session) fn return_to_shell(&mut self) {
        let exited: Vec<_> = self
            .programs
            .jobs
            .iter()
            .copied()
            .filter(|&pane| {
                self.mux.session(pane).is_some_and(|slot| !slot.available())
                    && self.launch.resume_policy().can_reap(pane)
            })
            .collect();
        for pane in exited {
            let Some(cwd) = self.mux.directory(pane) else {
                continue;
            };
            self.launch.resume_policy().forget(pane);
            self.dnd.end_pane(pane);
            self.launch.surfaces.remove(pane);
            self.mux.replace_pane_session(
                pane,
                PaneSlot::Dormant,
                cwd,
                PaneProgram::Local(String::new()),
            );
            for view in self.views.values() {
                lock_or_recover(&view.encoded_cells).remove(&pane);
            }
            self.queue_shell(pane);
        }
    }
}
