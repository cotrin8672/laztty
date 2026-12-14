//! All mutations, including observing process exit, run on one pane monitor.
use super::{
    super::persistence::{
        CwdSource, ExitState, OwnerKind, Relationship, Resume, VerificationSummary,
    },
    Hook, JobPeer,
    inspector::Identity,
    protocol::{self, Outcome, Verified},
};
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const MAX_OWNERS: usize = 64;
pub(super) const GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Owners {
    shell_root: bool,
    hook: Option<Hook>,
    entries: BTreeMap<u32, Owner>,
    sequence: u64,
}

struct Owner {
    // Keep a timestamp barrier even when an update removed the candidate.
    accepted: u64,
    live: Option<Live>,
}

struct Live {
    pid: u32,
    record: Arc<Resume>,
    identity: Identity,
    order: u64,
    exited: Option<Instant>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) pid: u32,
    pub(super) record: Arc<Resume>,
    pub(super) exited: Option<Instant>,
}

impl Choice {
    pub(super) fn mark_pending(&mut self) {
        if self.record.exit_state != ExitState::ExitPending {
            let record = Arc::make_mut(&mut self.record);
            record.confirm = true;
            record.exit_state = ExitState::ExitPending;
        }
    }
}

fn candidate(
    report: Verified,
    identity: &Identity,
    previous: Option<&Live>,
    owners: &Owners,
) -> Option<Arc<Resume>> {
    if let Some(old) = previous
        && old.identity.created == identity.created
        && old.record.argv == report.argv
        && old.record.cwd.as_ref().and_then(|path| path.to_str()) == report.cwd.as_deref()
    {
        // The owner timestamp barrier still advances, but a retransmission
        // must not create a new claim or cause a disk write.
        return Some(old.record.clone());
    }
    let mut id = [0; 16];
    getrandom::fill(&mut id).ok()?;
    let image = identity.image()?;
    let (owner_kind, relationship) = if identity.ancestry.len() == 1 {
        (OwnerKind::Root, Relationship::Root)
    } else if owners.is_shell_job(identity, &image) {
        (OwnerKind::Job, Relationship::DirectShellChild)
    } else {
        // A process being the root's child does not prove the root is a shell.
        (OwnerKind::Job, Relationship::Other)
    };
    Some(Arc::new(Resume {
        record_id: data_encoding::HEXLOWER.encode(&id),
        confirm: false,
        argv: report.argv,
        cwd_source: if report.cwd.is_some() {
            CwdSource::Reported
        } else {
            CwdSource::Default
        },
        cwd: report.cwd.map(Into::into),
        owner_kind,
        reported_at: report.time.checked_mul(1000)?,
        exit_state: ExitState::Running,
        verification_summary: VerificationSummary {
            image,
            relationship,
        },
    }))
}

impl Owners {
    pub(super) fn new(shell_root: bool, hook: Option<Hook>) -> Self {
        Self {
            shell_root,
            hook,
            ..Self::default()
        }
    }

    fn is_shell_job(&self, identity: &Identity, image: &Path) -> bool {
        if !self.shell_root {
            return false;
        }
        match identity.ancestry.as_slice() {
            [_, _] => true,
            // Only our one-shot helper is transparent. Keep the actual chain
            // for owner arbitration, and pin the peer against PID reuse.
            [root, parent, _] => {
                let Some((JobPeer(peer), approved)) =
                    self.hook.as_ref().and_then(|hook| hook.get())
                else {
                    return false;
                };
                peer.ancestry == [*root, *parent]
                    && peer.created <= identity.created
                    && !peer.exited()
                    && approved == image
            }
            _ => false,
        }
    }

    pub(super) fn apply(
        &mut self,
        body: &protocol::Authenticated,
        received: u64,
        inspect: impl FnOnce(u32) -> io::Result<Identity>,
    ) {
        let (pid, accepted, record) = match protocol::verify(body, received, |pid| {
            self.entries.get(&pid).map(|owner| owner.accepted)
        }) {
            Outcome::Ignore | Outcome::Reject(None, _) => return,
            Outcome::Reject(Some(pid), time) | Outcome::Clear(pid, time) => (pid, time, None),
            Outcome::Report(report) => (report.pid, report.time, Some(report)),
        };
        self.entries.retain(|_, owner| {
            owner.live.is_some() || received.saturating_sub(owner.accepted) <= 60
        });
        if self.entries.len() >= MAX_OWNERS && !self.entries.contains_key(&pid) {
            return;
        }
        // The MAC authenticates the pane, not the process. A failed lookup may
        // retire a previously pinned owner (even during exit grace), but must
        // not reserve a timestamp for an unverified PID.
        let pinned = self.entries.get(&pid).and_then(|owner| owner.live.as_ref());
        let identity = inspect(pid).ok();
        match (pinned, &identity) {
            (None, None) => return,
            (Some(old), Some(new)) if old.identity.created != new.created => return,
            _ => {}
        }
        let record = record
            .zip(identity.as_ref())
            .and_then(|(record, identity)| candidate(record, identity, pinned, self));
        let live = record.zip(identity).map(|(record, identity)| {
            self.sequence += 1;
            Live {
                pid,
                record,
                identity,
                order: self.sequence,
                exited: None,
            }
        });
        self.entries.insert(pid, Owner { accepted, live });
    }

    pub(super) fn refresh(&mut self, now: Instant) {
        for owner in self.entries.values_mut() {
            if let Some(live) = &mut owner.live
                && live.identity.exited()
            {
                if let Some(exited) = live.exited {
                    if now.duration_since(exited) >= GRACE {
                        owner.live = None;
                    }
                } else {
                    live.exited = Some(now);
                    Arc::make_mut(&mut live.record).exit_state = ExitState::ExitPending;
                }
            }
        }
    }

    pub(super) fn choice(&self) -> Option<Choice> {
        // Exclude descendants of registered owners before comparing independent branches.
        let mut roots = self
            .entries
            .values()
            .filter_map(|o| o.live.as_ref())
            .filter(|live| {
                !live
                    .identity
                    .ancestry
                    .iter()
                    .take_while(|&&pid| pid != live.pid)
                    .any(|pid| {
                        self.entries
                            .get(pid)
                            .and_then(|o| o.live.as_ref())
                            .is_some_and(|ancestor| {
                                ancestor.identity.created <= live.identity.created
                            })
                    })
            });
        let first = roots.next()?;
        let other = roots.max_by_key(|live| live.order);
        let selected = other
            .filter(|live| live.order > first.order)
            .unwrap_or(first);
        let mut record = selected.record.clone();
        if other.is_some() || selected.exited.is_some() {
            Arc::make_mut(&mut record).confirm = true;
        }
        Some(Choice {
            record,
            pid: selected.pid,
            exited: selected.exited,
        })
    }
}

#[cfg(test)]
mod tests;
