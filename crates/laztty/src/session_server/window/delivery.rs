//! Each attachment has separate control and asset writers. Neither holds the
//! session lock during I/O. The two writers share the pipe with the poll writer
//! for one packet at a time.
use crate::lock_or_recover;
use crate::{
    session_server::Cancel,
    session_wire::{self as wire, Lane, WindowPush, WireCodec},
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

fn lane(pipe: &Cancel, output: &super::Output, codec: WireCodec, kind: Lane) -> Result<PushSink> {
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
                    cancel();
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
        // discard a resource or close notification.
        overflow();
        false
    }))
}

pub(super) fn push_sink(
    pipe: &Cancel,
    output: &super::Output,
    asset: &super::Output,
    codec: WireCodec,
) -> Result<PushSink> {
    let control = lane(pipe, output, codec, Lane::Control)?;
    let assets = lane(pipe, asset, codec, Lane::Asset)?;
    Ok(Arc::new(move |push, permit| {
        if push.is_asset() {
            assets(push, permit)
        } else {
            control(push, permit)
        }
    }))
}

pub(super) fn images(
    writer: crate::session_quic::Writer,
    stop: Cancel,
) -> Result<mpsc::SyncSender<Vec<crate::session_frame::ImageBody>>> {
    let (tx, rx) = mpsc::sync_channel::<Vec<crate::session_frame::ImageBody>>(1);
    thread::Builder::new()
        .name("QUIC images".into())
        .spawn(move || {
            let output = Mutex::new(writer);
            for batch in rx {
                for item in batch {
                    if wire::write_window(&output, WireCodec::Binary, Lane::Image, &item).is_err() {
                        stop();
                        return;
                    }
                }
            }
        })?;
    Ok(tx)
}
