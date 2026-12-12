#![forbid(unsafe_code)]

use super::{DndInput, KittyDropStatus};
use crate::{Shared, TerminalEvent, TerminalSession};
use anyhow::{Result, anyhow};
use std::sync::{Arc, Weak, mpsc};

/// A handle for sending native drag results to a pane from any thread.
#[derive(Clone)]
pub struct KittyDndPort {
    worker: Weak<crate::worker::Worker>,
    writer: mpsc::Sender<Vec<u8>>,
    shared: Weak<Shared>,
}

impl KittyDndPort {
    /// Apply a GUI request on behalf of `owner`. For hover and drop it returns
    /// the client's current answer; for a gesture `Copy` means a drag was offered.
    pub fn send(&self, owner: u64, input: DndInput) -> Result<KittyDropStatus> {
        let writer = self.writer.clone();
        let shared = self
            .shared
            .upgrade()
            .ok_or_else(|| anyhow!("terminal closed"))?;
        let worker = self
            .worker
            .upgrade()
            .ok_or_else(|| anyhow!("terminal closed"))?;
        worker.try_query(move |screen| {
            let (status, replies) = screen.kitty_drop.input(owner, input);
            for (owner, event) in screen.kitty_drop.take_events() {
                (shared.notify)(TerminalEvent::KittyDnd { owner, event });
            }
            for bytes in replies {
                writer
                    .send(bytes)
                    .map_err(|_| anyhow!("terminal input closed"))?;
            }
            Ok(status)
        })?
    }

    /// Cancel drops and drags of an attachment that disconnected.
    pub fn detach(&self, owner: u64) {
        let Some(worker) = self.worker.upgrade() else {
            return;
        };
        let writer = self.writer.clone();
        let _ = worker.try_query(move |screen| {
            for bytes in screen.kitty_drop.detach(owner) {
                let _ = writer.send(bytes);
            }
            // The owner is gone; its events have no receiver.
            screen
                .kitty_drop
                .events
                .retain(|(event_owner, _)| *event_owner != owner);
        });
    }
}

impl TerminalSession {
    pub fn kitty_dnd_port(&self) -> KittyDndPort {
        KittyDndPort {
            worker: Arc::downgrade(&self.worker),
            writer: self.writer.clone(),
            shared: Arc::downgrade(&self.shared),
        }
    }

    pub fn kitty_dnd(&self, owner: u64, input: DndInput) -> Result<KittyDropStatus> {
        self.kitty_dnd_port().send(owner, input)
    }

    pub fn kitty_dnd_detach(&self, owner: u64) {
        self.kitty_dnd_port().detach(owner);
    }
}
