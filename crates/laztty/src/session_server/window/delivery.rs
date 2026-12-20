//! Each attachment has separate control and asset writers. Neither holds the
//! session lock during I/O. The two writers share the pipe with the poll writer
//! for one packet at a time.
use crate::lock_or_recover;
use crate::{
    session_pipe::Pipe,
    session_wire::{self as wire, Lane, PagePush, WindowPush, WireCodec},
};
use anyhow::Result;
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
};
use tokio::sync::OwnedSemaphorePermit;

mod backlog;
use backlog::{Backlog, Pending};

#[cfg(test)]
mod tests;

pub(in crate::session_server) type PushSink =
    Arc<dyn Fn(WindowPush, Option<OwnedSemaphorePermit>) -> bool + Send + Sync>;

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
                if Backlog::deliver(&used, &item, |push| {
                    wire::write_window(&writer, codec, kind, push)
                })
                .is_err()
                {
                    cancel.cancel();
                    break;
                }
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
