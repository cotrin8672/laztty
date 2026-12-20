use super::{Mutex, OwnedSemaphorePermit, PagePush, WindowPush, lock_or_recover, mpsc};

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
    gap: bool,
}

impl Backlog {
    pub(super) fn enqueue(
        &mut self,
        sender: &mpsc::SyncSender<Pending>,
        mut push: WindowPush,
        permit: Option<OwnedSemaphorePermit>,
    ) -> bool {
        let mut cost = push.cost();
        if matches!(push.action, PagePush::Event { .. }) {
            if self.gap {
                return true;
            }
            // Leave room for replies, lifecycle messages and the gap itself.
            if self.count >= 128 || self.bytes + cost > 32 << 20 {
                push.action = PagePush::Resync;
                cost = push.cost();
                self.gap = true;
            }
        }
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
        if matches!(item.push.action, PagePush::Resync) {
            // Later updates may not coalesce into a refresh already read by
            // the client. Keep the in-flight packet charged until it is sent.
            lock_or_recover(backlog).gap = false;
        }
        write(&item.push)?;
        let mut used = lock_or_recover(backlog);
        used.count -= 1;
        used.bytes -= item.cost;
        Ok(())
    }
}
