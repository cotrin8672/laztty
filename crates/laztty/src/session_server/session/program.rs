//! A program offer belongs to a single local view of this session.
//! Observing an offer never consumes the record. Only a durable claim does.
mod resolve;
mod start;

use super::{Command, DormantState, Live, PaneId, Reply, Session};
use crate::session_server::persistence::OwnerKind;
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
    fn lookup(&self, pane: PaneId) -> Option<Lookup> {
        let recovery = self.recovery.as_ref()?;
        if recovery.deciding.contains(&pane) || recovery.state(pane) != DormantState::ResumePending
        {
            return None;
        }
        Some(Lookup {
            record: recovery.candidates.get(&pane)?.clone(),
            path: self
                .programs
                .paths
                .get(&pane)
                .cloned()
                .unwrap_or_else(|| self.launch.path().map(str::to_owned)),
            saved: self.mux.directory(pane)?,
            default: self.launch.directory.clone(),
        })
    }

    fn selected(&self, view: u64, pane: PaneId) -> bool {
        self.programs.focused.contains(&view)
            && self
                .views
                .get(&view)
                .is_some_and(|v| v.location.pane == pane)
    }

    fn visible(&self, pane: PaneId) -> bool {
        self.mux
            .tab_for_pane(pane)
            .is_some_and(|tab| self.views.values().any(|v| v.location.tab == tab))
    }

    fn current(&self, view: Option<u64>, plan: &Plan) -> bool {
        self.layout_revision == plan.layout
            && match view {
                Some(view) => self.selected(view, plan.pane),
                None => {
                    self.visible(plan.pane)
                        && !self
                            .programs
                            .offers
                            .values()
                            .any(|offer| offer.plan.pane == plan.pane)
                }
            }
            && self
                .lookup(plan.pane)
                .is_some_and(|lookup| lookup.record.record_id == plan.lookup.record.record_id)
    }
}

impl Plan {
    fn prompt(&self, id: u64) -> ProgramPrompt {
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
        if offer.sent || self.frozen() || !live.current(Some(view), &offer.plan) {
            return None;
        }
        let offer = live.programs.offers.get_mut(&view)?;
        offer.sent = true;
        Some(offer.plan.prompt(offer.id))
    }

    pub(super) fn program_command(
        &self,
        mut guard: MutexGuard<'_, Option<Live>>,
        view: u64,
        layout: Option<u64>,
        command: Command,
    ) -> Result<(Reply, bool)> {
        match command {
            Command::UseShell(pane) => self.use_shell(guard, view, layout, pane)?,
            Command::InspectProgram(pane) => self.inspect(guard, view, layout, pane)?,
            Command::DecideProgram { id, action } => {
                let live = guard.as_mut().context("session has ended")?;
                let plan = live.programs.take(view, id);
                if action == ProgramAction::Cancel {
                    return Ok((Reply::Ok, false));
                }
                let plan = plan.context("program request expired")?;
                ensure!(
                    layout == Some(plan.layout) && live.current(Some(view), &plan),
                    "program request expired"
                );
                if action == ProgramAction::Shell {
                    self.use_shell(guard, view, layout, plan.pane)?;
                } else {
                    drop(guard);
                    self.start_plan(Some(view), plan)?;
                }
            }
            _ => unreachable!(),
        }
        Ok((Reply::Ok, false))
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
                lookup.resolve()
            } else {
                lookup.disabled()
            },
            lookup,
        };
        let mut guard = self.lock_live();
        let live = guard.as_mut().context("session has ended")?;
        ensure!(
            !self.frozen() && live.current(Some(view), &plan),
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
                id,
                sent: false,
                plan,
            },
        );
        live.views[&view].wake.notify();
        Ok(())
    }
}
