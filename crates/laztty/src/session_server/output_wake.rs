// The model test compiles this module with Loom's synchronization primitives.
use super::output_sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

#[derive(Clone)]
pub(super) struct SessionKey {
    pub(super) name: std::sync::Arc<str>,
    pub(super) id: u64,
}

#[derive(Clone)]
pub(super) struct Wake {
    event: Arc<OutputWake>,
    output: mpsc::Sender<Arc<OutputWake>>,
}

pub(super) struct OutputWake {
    key: SessionKey,
    pending: AtomicBool,
}

impl Wake {
    pub(super) fn new(key: SessionKey, output: mpsc::Sender<Arc<OutputWake>>) -> Self {
        Self {
            event: Arc::new(OutputWake {
                key,
                pending: AtomicBool::new(false),
            }),
            output,
        }
    }

    pub(super) fn key(&self) -> &SessionKey {
        &self.event.key
    }

    pub(super) fn ready(&self) {
        if !self.event.pending.swap(true, Ordering::AcqRel) {
            let _ = self.output.send(Arc::clone(&self.event));
        }
    }
}

impl OutputWake {
    pub(super) fn drain<T>(&self, process: impl FnOnce(&SessionKey) -> T) -> T {
        // A final wake racing the drain either queues a new notification or
        // publishes the child's ended flag before this drain examines it.
        self.pending.swap(false, Ordering::AcqRel);
        process(&self.key)
    }
}
