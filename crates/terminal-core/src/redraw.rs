//! Order display publication, redraw coalescing and the unconditional EOF wake.
use crate::{
    Shared, TerminalEvent, TerminalSession,
    worker::{Display, DisplayFrame, lock_or_recover},
};
use std::sync::{Arc, atomic::Ordering};

impl Shared {
    pub(crate) fn publish_display(
        &self,
        display: Arc<Display>,
        frame: Option<Arc<DisplayFrame>>,
        notify: bool,
    ) {
        let previous = {
            let mut latest = lock_or_recover(&self.display);
            let status = std::mem::replace(&mut latest.status, display);
            let cached = frame.map(|frame| std::mem::replace(&mut latest.cached, frame));
            (status, cached)
        };
        drop(previous);
        if notify && !self.pending.swap(true, Ordering::AcqRel) {
            (self.notify)(TerminalEvent::Output);
        }
    }

    pub(crate) fn finish_output(&self) {
        self.ended.store(true, Ordering::Release);
        (self.notify)(TerminalEvent::Output);
    }
}

impl TerminalSession {
    /// Allow the next notification even when a hidden pane wasn't drawn.
    pub fn acknowledge_redraw(&self) {
        self.shared.pending.store(false, Ordering::Release);
    }

    /// Consume and return whether this session queued a redraw since the last check.
    pub fn take_redraw(&self) -> bool {
        self.shared.pending.swap(false, Ordering::AcqRel)
    }

    pub fn exited(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }
}
