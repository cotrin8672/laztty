//! A program offer belongs to a single local view of this session.
//! Observing an offer never consumes the record. Only a durable claim does.
mod resolve;
mod start;

use super::{Command, DormantState, Live, PaneId, Reply, Session, recovery::Decision};
use crate::persistence::OwnerKind;
use crate::session_wire::{ProgramAction, ProgramPrompt};
use anyhow::{Context, Result, ensure};
pub(in crate::session_server) use resolve::ShellImage;
use resolve::{Lookup, Resolved};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::MutexGuard,
};

#[derive(Default)]
pub(super) struct Programs {
    focused: BTreeSet<u64>,
    offers: BTreeMap<u64, Offer>,
    checked: BTreeSet<PaneId>,
    paths: BTreeMap<PaneId, Option<String>>,
    pub(super) jobs: BTreeSet<PaneId>,
    next: u64,
}

struct Offer {
    policy_eligible: bool,
    id: u64,
    sent: bool,
    plan: Plan,
}

struct Plan {
    pane: PaneId,
    layout: u64,
    lookup: Lookup,
    resolved: Resolved,
}

impl Programs {
    pub(super) fn focus(&mut self, view: u64, focused: bool) {
        if focused {
            self.focused.insert(view);
        } else {
            self.detach(view);
        }
    }

    pub(super) fn detach(&mut self, view: u64) {
        self.focused.remove(&view);
        self.dismiss(view);
    }

    pub(super) fn dismiss(&mut self, view: u64) {
        self.offers.remove(&view);
    }

    pub(super) fn invalidate(&mut self) {
        self.offers.clear();
    }

    pub(super) fn forget(&mut self, pane: PaneId) {
        self.offers.retain(|_, offer| offer.plan.pane != pane);
        self.checked.remove(&pane);
        self.paths.remove(&pane);
    }

    fn take(&mut self, view: u64, id: u64) -> Option<Plan> {
        let offer = self.offers.get(&view)?;
        if offer.id != id || !offer.sent {
            return None;
        }
        Some(self.offers.remove(&view)?.plan)
    }
}

impl Live {
    fn approved_program(&mut self, view: u64, layout: Option<u64>, id: u64) -> Result<Plan> {
        let plan = self
            .programs
            .take(view, id)
            .context("program request expired")?;
        ensure!(
            layout == Some(plan.layout) && self.current_offer(view, &plan),
            "program request expired"
        );
        Ok(plan)
    }

    fn cancel_preparation(&mut self, view: u64, layout: Option<u64>, pane: PaneId) -> Result<()> {
        ensure!(
            layout == Some(self.layout_revision) && self.visible_to_owner(view, pane),
            "program is not visible"
        );
        let recovery = self.recovery.as_mut().context("no pending program")?;
        ensure!(
            recovery.state_for_view(pane, view) == DormantState::PreparingShell,
            "no matching shell preparation"
        );
        // The worker retains the decision slot until it drops the hook. No
        // record has been consumed and a late hook cannot proceed to claim.
        recovery.decisions.insert(pane, Decision::Reserved);
        Ok(())
    }

    fn lookup(&self, pane: PaneId) -> Option<Lookup> {
        let recovery = self.recovery.as_ref()?;
        let candidate =
            crate::session_transitions::candidate(&recovery.decisions, &recovery.candidates, pane)?;
        if recovery.state(pane) != DormantState::ResumePending {
            return None;
        }
        Some(Lookup {
            record: candidate.clone(),
            path: self
                .programs
                .paths
                .get(&pane)
                .cloned()
                .unwrap_or_else(|| self.launch.path()),
            saved: self.mux.directory(pane)?,
            default: self.launch.directory.clone(),
        })
    }

    fn visible_to_owner(&self, view: u64, pane: PaneId) -> bool {
        self.programs.focused.contains(&view)
            && self
                .views
                .get(&view)
                .is_some_and(|v| self.mux.visible_rect_in(v.location.tab, pane).is_some())
    }

    fn visible(&self, pane: PaneId) -> bool {
        self.mux
            .tab_for_pane(pane)
            .is_some_and(|tab| self.views.values().any(|v| v.location.tab == tab))
    }

    fn same_candidate(&self, plan: &Plan) -> bool {
        self.lookup(plan.pane)
            .is_some_and(|lookup| lookup.record.record_id == plan.lookup.record.record_id)
    }

    fn current_offer(&self, view: u64, plan: &Plan) -> bool {
        self.layout_revision == plan.layout
            && self.programs.focused.contains(&view)
            && self
                .views
                .get(&view)
                .is_some_and(|v| v.location.pane == plan.pane)
            && self.same_candidate(plan)
    }

    fn current(&self, view: Option<u64>, plan: &Plan) -> bool {
        // After approval, a shell job belongs to its original pane, even if
        // a split selects a neighbour. complete_shell applies the latest size.
        let eligible = match view {
            Some(view) if plan.lookup.record.owner_kind == OwnerKind::Job => {
                self.visible_to_owner(view, plan.pane)
            }
            Some(view) => return self.current_offer(view, plan),
            None => {
                self.visible(plan.pane)
                    && !self
                        .programs
                        .offers
                        .values()
                        .any(|offer| offer.plan.pane == plan.pane)
            }
        };
        eligible && self.same_candidate(plan)
    }
}

impl Plan {
    fn prompt(&self, id: u64, policy_eligible: bool) -> ProgramPrompt {
        let record = &self.lookup.record;
        ProgramPrompt {
            id,
            pane: self.pane,
            layout: self.layout,
            image: self
                .resolved
                .image
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            argv: record.argv.clone(),
            cwd: self.resolved.cwd.to_string_lossy().into_owned(),
            source: format!(
                "OSC 7577 · {:?} · {:?} · cwd {:?} · {:?}",
                record.owner_kind,
                record.verification_summary.relationship,
                record.cwd_source,
                record.exit_state
            ),
            reason: self.resolved.reason.clone(),
            job: record.owner_kind == OwnerKind::Job,
            policy_eligible,
        }
    }
}

impl Session {
    pub(in crate::session_server) fn take_program_prompt(
        &self,
        view: u64,
    ) -> Option<ProgramPrompt> {
        let mut guard = self.lock_live();
        let live = guard.as_mut()?;
        let offer = live.programs.offers.get(&view)?;
        if offer.sent || self.frozen() || !live.current_offer(view, &offer.plan) {
            return None;
        }
        let offer = live.programs.offers.get_mut(&view)?;
        offer.sent = true;
        Some(offer.plan.prompt(offer.id, offer.policy_eligible))
    }

    // Consume the offer in pipe order. Shell profiles can take seconds to
    // start, so the window must remain able to poll and cancel in the meantime.
    pub(in crate::session_server) fn resume_from_window(
        self: &std::sync::Arc<Self>,
        view: u64,
        layout: Option<u64>,
        id: u64,
        automatic: bool,
        failed: impl FnOnce(anyhow::Error) + Send + 'static,
    ) -> Result<Reply> {
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        ensure!(!self.frozen(), "session is shutting down");
        let plan = live.approved_program(view, layout, id)?;
        drop(guard);
        // The function's "auto" is the window's word, not the user's: hold it
        // to the same evidence as `resume: "auto"` before skipping the review.
        ensure!(
            !automatic || self.automatic_allowed(&plan),
            "program needs a review before it can resume"
        );
        if plan.lookup.record.owner_kind == OwnerKind::Job {
            let session = self.clone();
            std::thread::Builder::new()
                .name("prepare shell job".into())
                .spawn(move || {
                    if let Err(error) = session.start_plan(Some(view), plan) {
                        failed(error);
                    }
                })?;
        } else {
            self.start_plan(Some(view), plan)?;
        }
        Ok(Reply::Ok)
    }

    pub(super) fn program_command(
        &self,
        mut guard: MutexGuard<'_, Option<Live>>,
        view: u64,
        layout: Option<u64>,
        command: Command,
    ) -> Result<(Reply, bool)> {
        match command {
            Command::CancelPreparation(pane) => {
                let live = guard.as_mut().context("session has ended")?;
                live.cancel_preparation(view, layout, pane)?;
            }
            Command::UseShell(pane) => self.use_shell(guard, view, layout, pane)?,
            Command::InspectProgram(pane) => self.inspect(guard, view, layout, pane)?,
            Command::DecideProgram { id, action } => {
                let live = guard.as_mut().context("session has ended")?;
                if action == ProgramAction::Cancel {
                    live.programs.take(view, id);
                    return Ok((Reply::Ok, false));
                }
                let plan = live.approved_program(view, layout, id)?;
                if action == ProgramAction::Shell {
                    self.use_shell(guard, view, layout, plan.pane)?;
                } else {
                    drop(guard);
                    ensure!(
                        action != ProgramAction::Automatic || self.automatic_allowed(&plan),
                        "program needs a review before it can resume"
                    );
                    self.start_plan(Some(view), plan)?;
                }
            }
            _ => unreachable!(),
        }
        Ok((Reply::Ok, false))
    }

    /// The gate shared by `resume: "auto"` and a resume function's `"auto"`:
    /// a clean-shutdown save and a candidate whose recorded owner and verified
    /// image match what would run. Anything else keeps the human review.
    fn automatic_allowed(&self, plan: &Plan) -> bool {
        self.active_policy.enabled()
            && self.writer.as_ref().is_some_and(|w| w.was_clean())
            && plan.resolved.automatic(&plan.lookup)
    }

    fn inspect(
        &self,
        mut guard: MutexGuard<'_, Option<Live>>,
        view: u64,
        layout: Option<u64>,
        pane: PaneId,
    ) -> Result<()> {
        let live = guard.as_mut().context("session has ended")?;
        let location = live
            .views
            .get(&view)
            .context("attachment has ended")?
            .location;
        ensure!(
            layout == Some(live.layout_revision)
                && live.programs.focused.contains(&view)
                && live.mux.tab_for_pane(pane) == Some(location.tab),
            "program is not visible"
        );
        let lookup = live.lookup(pane).context("no pending program")?;
        live.focus_pane(view, pane)?;
        live.programs.dismiss(view);
        let layout = live.layout_revision;
        drop(guard);
        let plan = Plan {
            pane,
            layout,
            resolved: if self.active_policy.enabled() {
                lookup.for_prompt()
            } else {
                lookup.disabled()
            },
            lookup,
        };
        let policy_eligible = self.automatic_allowed(&plan);
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        ensure!(
            !self.frozen() && live.current_offer(view, &plan),
            "program request expired"
        );
        let id = live
            .programs
            .next
            .checked_add(1)
            .context("program request overflow")?;
        live.programs.next = id;
        live.programs.offers.insert(
            view,
            Offer {
                policy_eligible,
                id,
                sent: false,
                plan,
            },
        );
        live.views[&view].wake.notify();
        Ok(())
    }
}
