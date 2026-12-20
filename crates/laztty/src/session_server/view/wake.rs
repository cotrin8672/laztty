use super::{lock_or_recover, wake_sync};
use std::time::Duration;
use wake_sync::{
    Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub struct ViewWake {
    pub(super) seq: Mutex<u64>,
    changed: Condvar,
    closed: AtomicBool,
}

impl ViewWake {
    pub fn seq(&self) -> u64 {
        *lock_or_recover(&self.seq)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn notify(&self) {
        let mut seq = lock_or_recover(&self.seq);
        *seq = seq.wrapping_add(1);
        self.changed.notify_all();
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notify();
    }

    pub fn wait_timeout(&self, seen: u64, timeout: Duration) {
        let guard = lock_or_recover(&self.seq);
        if *guard != seen || self.is_closed() {
            return;
        }
        let _ = self.changed.wait_timeout(guard, timeout);
    }
}
