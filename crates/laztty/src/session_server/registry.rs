//! Close/open admission and select sessions under the same lock as publication.
//! Actual freeze/thaw (and slow saves) still happen outside the registry lock.
use super::{Arc, Ordering, Server, Session, SessionKey, Slot, lock_or_recover};

impl Server {
    pub(super) fn publish(&self, key: &SessionKey, session: &Arc<Session>) {
        let mut sessions = lock_or_recover(&self.sessions);
        // Once durable, even a session started during a query must be
        // discoverable on cancellation. A late publication stays dirty.
        if self.frozen.load(Ordering::Acquire) {
            session.freeze();
        }
        sessions.insert(key.name.clone(), Slot::Running(session.clone()));
    }
    pub(super) fn snapshot_gate(&self, cancel: bool) -> Vec<Arc<Session>> {
        if !cancel {
            self.frozen.store(true, Ordering::Release);
        }
        let slots = lock_or_recover(&self.sessions);
        if cancel {
            self.frozen.store(false, Ordering::Release);
        }
        slots
            .values()
            .filter_map(|slot| match slot {
                Slot::Running(session) => Some(Arc::clone(session)),
                Slot::Starting(_) => None,
            })
            .collect()
    }
}
