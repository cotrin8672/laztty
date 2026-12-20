use super::{Mutex, OwnedSemaphorePermit, WindowPush, lock_or_recover, mpsc};

pub(super) struct Pending {
    pub(super) push: WindowPush,
    cost: usize,
    // Don't start loading the next body until the last packet has been sent.
    _asset: Option<OwnedSemaphorePermit>,
}

#[derive(Default)]
pub(super) struct Backlog {
    pub(super) count: usize,
    pub(super) bytes: usize,
}

impl Backlog {
    pub(super) fn enqueue(
        &mut self,
        sender: &mpsc::SyncSender<Pending>,
        push: WindowPush,
        permit: Option<OwnedSemaphorePermit>,
    ) -> bool {
        let cost = push.cost();
        if self.bytes + cost > 96 << 20
            || sender
                .try_send(Pending {
                    push,
                    cost,
                    _asset: permit,
                })
                .is_err()
        {
            return false;
        }
        self.count += 1;
        self.bytes += cost;
        true
    }

    // The wire write may become visible to the reader before it returns.
    pub(super) fn deliver<E>(
        backlog: &Mutex<Self>,
        item: &Pending,
        write: impl FnOnce(&WindowPush) -> Result<(), E>,
    ) -> Result<(), E> {
        write(&item.push)?;
        let mut used = lock_or_recover(backlog);
        used.count -= 1;
        used.bytes -= item.cost;
        Ok(())
    }
}
