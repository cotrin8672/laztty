use super::{Arc, Ordering, Status};

/// Owned by the queued request. A closed queue or a clean barrier can drop
/// it without explicitly acknowledging it.
pub(super) struct Report(Arc<Status>);

impl Drop for Report {
    fn drop(&mut self) {
        self.0.report_pending.store(false, Ordering::Release);
        self.0.notify();
    }
}

impl Report {
    pub(super) fn new(status: &Arc<Status>) -> Self {
        status.report_pending.store(true, Ordering::Release);
        Self(status.clone())
    }
}

impl Status {
    pub(super) fn notify(&self) {
        if let Some(wake) = self.wake.get() {
            wake.ready();
        }
    }

    pub(super) fn record_exit(&self, deleted: bool) {
        let flag = if deleted {
            &self.deleted
        } else {
            &self.stopped
        };
        flag.store(true, Ordering::Release);
        self.notify();
    }
}
