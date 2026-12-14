//! Each attachment has separate control and asset writers. Neither holds the
//! session lock during I/O. The two writers share the pipe with the poll writer
//! for one packet at a time.
use crate::{
    session_pipe::Pipe,
    session_wire::{self as wire, Lane, PagePush, WindowPush, WireCodec},
};
use anyhow::Result;
use laztty_core::lock_or_recover;
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
};
use tokio::sync::OwnedSemaphorePermit;

#[cfg(test)]
mod tests;

pub(in crate::session_server) type PushSink =
    Arc<dyn Fn(WindowPush, Option<OwnedSemaphorePermit>) -> bool + Send + Sync>;

struct Pending {
    push: WindowPush,
    cost: usize,
    // Don't start loading the next body until the last packet has been sent.
    _asset: Option<OwnedSemaphorePermit>,
}

#[derive(Default)]
struct Backlog {
    count: usize,
    bytes: usize,
    gap: bool,
}

impl Backlog {
    fn enqueue(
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

    fn sent(&mut self, item: &Pending) {
        self.count -= 1;
        self.bytes -= item.cost;
        if matches!(item.push.action, PagePush::Resync) {
            self.gap = false;
        }
    }
}

fn lane(pipe: &Pipe, output: &Arc<Mutex<Pipe>>, codec: WireCodec, kind: Lane) -> Result<PushSink> {
    let (tx, rx) = mpsc::sync_channel::<Pending>(256);
    let backlog = Arc::new(Mutex::new(Backlog::default()));
    let used = backlog.clone();
    let writer = output.clone();
    let cancel = pipe.clone();
    thread::Builder::new()
        .name("session page delivery".into())
        .spawn(move || {
            for item in rx {
                if wire::write_window(&writer, codec, kind, &item.push).is_err() {
                    cancel.cancel();
                    break;
                }
                lock_or_recover(&used).sent(&item);
            }
        })?;
    let overflow = pipe.clone();
    Ok(Arc::new(move |push, permit| {
        if lock_or_recover(&backlog).enqueue(&tx, push, permit) {
            return true;
        }
        // Irrecoverable control overflow or writer failure. Never silently
        // discard a reply and leave a page waiting forever.
        overflow.cancel();
        false
    }))
}

pub(super) fn push_sink(
    pipe: &Pipe,
    output: &Arc<Mutex<Pipe>>,
    codec: WireCodec,
) -> Result<PushSink> {
    let events = lane(pipe, output, codec, Lane::Control)?;
    let assets = lane(pipe, output, codec, Lane::Asset)?;
    Ok(Arc::new(move |push, permit| {
        if push.is_asset() {
            assets(push, permit)
        } else {
            events(push, permit)
        }
    }))
}
