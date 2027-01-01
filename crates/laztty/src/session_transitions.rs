//! Session decisions made under the caller's lock. Keep I/O outside the transitions.
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

pub(crate) fn claim_ticket<K: Eq + Hash, V>(tickets: &mut HashMap<K, V>, key: &K) -> Option<V> {
    tickets.remove(key)
}

/// Select the exact attachment to retire, rejecting stale retries before insertion.
pub(crate) fn replacement<V, T>(
    views: &BTreeMap<u64, V>,
    attempt: u64,
    same_window: impl Fn(&V) -> Option<(u64, T)>,
) -> Result<Option<(u64, T)>, &'static str> {
    for (&id, view) in views {
        if let Some((current, cancel)) = same_window(view) {
            if attempt <= current {
                return Err("obsolete window attempt");
            }
            return Ok(Some((id, cancel)));
        }
    }
    Ok(None)
}

pub(crate) fn detach<V>(views: &mut BTreeMap<u64, V>, id: u64) -> Option<V> {
    views.remove(&id)
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub(crate) enum Decision {
    Reserved,
    Preparing(Option<u64>),
}

pub(crate) fn candidate<'a, V>(
    decisions: &BTreeMap<u64, Decision>,
    candidates: &'a BTreeMap<u64, V>,
    pane: u64,
) -> Option<&'a V> {
    if decisions.contains_key(&pane) {
        return None;
    }
    candidates.get(&pane)
}

pub(crate) fn reserve(decisions: &mut BTreeMap<u64, Decision>, pane: u64) {
    decisions.insert(pane, Decision::Reserved);
}

/// Release the reservation and consume a successful claim in the same critical section.
pub(crate) fn finish_claim<V>(
    decisions: &mut BTreeMap<u64, Decision>,
    candidates: &mut BTreeMap<u64, V>,
    pane: u64,
    success: bool,
) -> Option<Decision> {
    let decision = decisions.remove(&pane)?;
    if success {
        candidates.remove(&pane);
    }
    Some(decision)
}

pub(crate) fn allowed(frozen: bool, current: impl FnOnce() -> bool) -> bool {
    !frozen && current()
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub(crate) enum Write {
    Layout,
    Delete,
    Seal(bool),
}

impl Write {
    pub(crate) fn supersedes(self, failed: Self) -> bool {
        failed != Self::Delete || self == Self::Delete
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub(crate) enum Phase {
    Unpublished,
    Published,
    Deleting(usize),
    Shutdown(bool),
}

// Hold the binding through short outages, then retain the last confirmed generation.
const DELETE_RETRIES: usize = 4;

impl Phase {
    pub(crate) fn retry(&mut self, layout_retry: impl FnOnce() -> bool) -> bool {
        match self {
            Self::Unpublished | Self::Shutdown(_) | Self::Deleting(0) => false,
            Self::Published => layout_retry(),
            Self::Deleting(left) => {
                *left -= 1;
                true
            }
        }
    }

    pub(crate) fn begin(&mut self, write: Write) -> bool {
        if matches!(self, Self::Shutdown(true)) && !matches!(write, Write::Seal(_)) {
            return false;
        }
        match write {
            Write::Seal(retry) => *self = Self::Shutdown(retry),
            // A deletion must retire even an unpublished writer's saved binding.
            Write::Delete if !matches!(self, Self::Deleting(_)) => {
                *self = Self::Deleting(DELETE_RETRIES)
            }
            _ => {}
        }
        true
    }

    pub(crate) fn complete(&mut self, ok: bool) -> Completion {
        match self {
            Self::Shutdown(true) if !ok => Completion::Park,
            Self::Shutdown(_) => Completion::Stop,
            Self::Deleting(_) if ok => Completion::Stop,
            _ if ok => {
                *self = Self::Published;
                Completion::Published
            }
            _ => Completion::Failed,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Completion {
    Park,
    Stop,
    Published,
    Failed,
}
