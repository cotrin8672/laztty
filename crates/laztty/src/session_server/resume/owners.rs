//! All mutations, including observing process exit, run on one pane monitor.
use super::{
    inspector::Identity,
    protocol::{self, Outcome, Verified},
};
use std::{
    collections::BTreeMap,
    io,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const MAX_OWNERS: usize = 64;
const GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Owners {
    entries: BTreeMap<u32, Owner>,
    sequence: u64,
}

struct Owner {
    // Keep a timestamp barrier even when an update removed the candidate.
    accepted: u64,
    live: Option<Live>,
}

struct Live {
    record: Arc<Verified>,
    identity: Identity,
    order: u64,
    exited: Option<Instant>,
}

pub(super) struct Choice {
    pub(super) record: Arc<Verified>,
    created: u64,
    pub(super) confirm: bool,
}

impl PartialEq for Choice {
    fn eq(&self, other: &Self) -> bool {
        self.created == other.created
            && self.confirm == other.confirm
            && self.record.pid == other.record.pid
            && self.record.argv == other.record.argv
            && self.record.cwd == other.record.cwd
    }
}

impl Owners {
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
        let live = record.zip(identity).map(|(record, identity)| {
            self.sequence += 1;
            Live {
                record: Arc::new(record),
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
                && now.duration_since(*live.exited.get_or_insert(now)) >= GRACE
            {
                owner.live = None;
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
                    .take_while(|&&pid| pid != live.record.pid)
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
        Some(Choice {
            record: selected.record.clone(),
            created: selected.identity.created,
            confirm: other.is_some() || selected.exited.is_some(),
        })
    }
}

#[cfg(test)]
mod tests;
