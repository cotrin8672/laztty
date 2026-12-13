//! Per-PTY protocol state. A verified command is only a candidate. No command
//! is persisted, forwarded to a view, or run by this receiver.
mod protocol;

use laztty_core::lock_or_recover;
use protocol::{Outcome, Verified};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_OWNERS: usize = 64;

pub(super) struct Receiver {
    token: String,
    owners: Mutex<BTreeMap<u32, Owner>>,
}

struct Owner {
    // Preserve the replay barrier through clear and reject.
    accepted: u64,
    record: Option<Verified>,
}

impl Receiver {
    pub(super) fn receive(&self, body: &[u8]) -> bool {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return false;
        };
        self.apply(body, now.as_secs())
    }

    fn apply(&self, body: &[u8], now: u64) -> bool {
        let mut owners = lock_or_recover(&self.owners);
        let (pid, accepted, record) =
            match protocol::verify(body, self.token.as_bytes(), now, |pid| {
                owners.get(&pid).map(|owner| owner.accepted)
            }) {
                Outcome::Ignore | Outcome::Reject(None) => return false,
                Outcome::Reject(Some(pid)) => {
                    return owners
                        .get_mut(&pid)
                        .and_then(|owner| owner.record.take())
                        .is_some();
                }
                Outcome::Clear(pid, time) => (pid, time, None),
                Outcome::Report(report) => (report.pid, report.time, Some(report)),
            };
        owners
            .retain(|_, owner| owner.record.is_some() || now.saturating_sub(owner.accepted) <= 60);
        if owners.len() >= MAX_OWNERS && !owners.contains_key(&pid) {
            return false;
        }
        let old = owners.insert(pid, Owner { accepted, record });
        match (old.and_then(|o| o.record), &owners[&pid].record) {
            (None, None) => false,
            (Some(a), Some(b)) => a.argv != b.argv || a.cwd != b.cwd,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests;
