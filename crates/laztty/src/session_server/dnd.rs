//! OSC 72 events waiting for the attachment that owns the transfer.
//! Terminal workers push here without the session lock; window polls drain it.
use crate::session_wire::PaneDnd;
use laztty_core::lock_or_recover;
use laztty_core::{DndBytes, DndEvent};
use laztty_session::PaneId;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

/// Payload bytes carried by one window reply, well below the wire limit.
const REPLY_BUDGET: usize = 8 << 20;
const PRESENTED_CHUNK: usize = 256 << 10;
/// Undelivered events per attachment. A window that stops polling loses its
/// transfers instead of growing the server without bound.
const QUEUE_LIMIT: usize = 96 << 20;

#[derive(Clone, Default)]
pub(super) struct DndOutbox(Arc<Mutex<BTreeMap<u64, Queue>>>);

#[derive(Default)]
struct Queue {
    events: VecDeque<PaneDnd>,
    bytes: usize,
    overflowed: bool,
}

impl DndOutbox {
    pub fn attach(&self, owner: u64) {
        lock_or_recover(&self.0).entry(owner).or_default();
    }

    pub fn detach(&self, owner: u64) {
        lock_or_recover(&self.0).remove(&owner);
    }

    /// Queue an event for a live attachment. Events for other owners are dropped.
    pub fn push(&self, owner: u64, pane: PaneId, mut event: DndEvent) {
        let mut queues = lock_or_recover(&self.0);
        let Some(queue) = queues.get_mut(&owner) else {
            return;
        };
        // A client may pre-send 64 MiB. Split its data across replies whose
        // framing and base64 expansion both fit within the wire limit.
        if payload_size(&event) > REPLY_BUDGET
            && let DndEvent::DragStart {
                generation,
                presented,
                ..
            } = &mut event
        {
            for (index, payload) in presented.iter_mut().enumerate() {
                if let Some(DndBytes(bytes)) = payload.take() {
                    if bytes.is_empty() {
                        *payload = Some(DndBytes(bytes));
                    } else {
                        for chunk in bytes.chunks(PRESENTED_CHUNK) {
                            queue.push(
                                pane,
                                DndEvent::DragPresented {
                                    generation: *generation,
                                    index: index as u32,
                                    data: DndBytes(chunk.to_vec()),
                                },
                            );
                            if queue.overflowed {
                                return;
                            }
                        }
                    }
                }
            }
        }
        queue.push(pane, event);
    }

    pub fn end_pane(&self, pane: PaneId) {
        for queue in lock_or_recover(&self.0).values_mut() {
            queue.events.retain(|queued| {
                if queued.pane == pane {
                    queue.bytes = queue.bytes.saturating_sub(payload_size(&queued.event));
                    false
                } else {
                    true
                }
            });
            queue.events.push_back(PaneDnd {
                pane,
                event: DndEvent::PaneEnded,
            });
            queue.bytes += payload_size(&DndEvent::PaneEnded);
        }
    }

    /// Events for one window reply, oldest first.
    pub fn take(&self, owner: u64) -> Vec<PaneDnd> {
        let mut queues = lock_or_recover(&self.0);
        let Some(queue) = queues.get_mut(&owner) else {
            return Vec::new();
        };
        let mut taken = Vec::new();
        let mut budget = 0;
        while let Some(next) = queue.events.front() {
            let size = payload_size(&next.event);
            if !taken.is_empty() && budget + size > REPLY_BUDGET {
                break;
            }
            budget += size;
            queue.bytes = queue.bytes.saturating_sub(size);
            taken.push(queue.events.pop_front().unwrap());
        }
        if queue.events.is_empty() {
            queue.overflowed = false;
        }
        taken
    }

    pub fn has_pending(&self, owner: u64) -> bool {
        lock_or_recover(&self.0)
            .get(&owner)
            .is_some_and(|queue| !queue.events.is_empty())
    }
}

impl Queue {
    fn push(&mut self, pane: PaneId, event: DndEvent) {
        let size = payload_size(&event);
        if self.overflowed || self.bytes + size > QUEUE_LIMIT {
            if !self.overflowed {
                self.overflowed = true;
                self.events.push_back(PaneDnd {
                    pane,
                    event: overflow(&event),
                });
            }
            return;
        }
        self.bytes += size;
        self.events.push_back(PaneDnd { pane, event });
    }
}

fn payload_size(event: &DndEvent) -> usize {
    // Base64 text plus a little framing per event.
    64 + match event {
        DndEvent::DragData { data, .. }
        | DndEvent::DragPresented { data, .. }
        | DndEvent::DragFile { data, .. } => data.0.len().div_ceil(3) * 4,
        DndEvent::DragStart {
            mimes, presented, ..
        } => {
            mimes.iter().map(String::len).sum::<usize>()
                + presented
                    .iter()
                    .flatten()
                    .map(|bytes| bytes.0.len().div_ceil(3) * 4)
                    .sum::<usize>()
        }
        _ => 0,
    }
}

/// The terminal event that ends the transfer an overflowing event belongs to.
fn overflow(event: &DndEvent) -> DndEvent {
    match *event {
        DndEvent::DragData { generation, .. }
        | DndEvent::DragPresented { generation, .. }
        | DndEvent::DragFile { generation, .. }
        | DndEvent::DragError { generation, .. }
        | DndEvent::DragCancelled { generation }
        | DndEvent::DragStart { generation, .. } => DndEvent::DragCancelled { generation },
        DndEvent::Read { generation, .. }
        | DndEvent::CloseDirectory { generation, .. }
        | DndEvent::DropFinished { generation, .. } => DndEvent::DropFinished {
            generation,
            operation: 0,
        },
        DndEvent::DropStarted { transfer, .. } => DndEvent::DropRejected { transfer },
        DndEvent::DropStatus { hover, status } => DndEvent::DropStatus { hover, status },
        DndEvent::DropRejected { transfer } => DndEvent::DropRejected { transfer },
        DndEvent::PaneEnded => DndEvent::PaneEnded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_core::{DndBytes, DndKey, KittyDropStatus};

    fn data(generation: u64, len: usize) -> DndEvent {
        DndEvent::DragData {
            generation,
            index: 0,
            data: DndBytes(vec![0; len]),
            end: false,
        }
    }

    #[test]
    fn events_reach_only_attached_owners_in_bounded_replies() {
        let outbox = DndOutbox::default();
        let copy = || DndEvent::DropStatus {
            hover: 1,
            status: KittyDropStatus::Copy,
        };
        outbox.push(1, 3, copy());
        assert!(outbox.take(1).is_empty(), "unattached owners get nothing");

        outbox.attach(1);
        outbox.attach(2);
        outbox.push(1, 3, copy());
        outbox.push(
            1,
            3,
            DndEvent::Read {
                generation: 4,
                key: DndKey {
                    x: 1,
                    y: 0,
                    handle: 0,
                },
            },
        );
        outbox.push(
            2,
            5,
            DndEvent::DropStatus {
                hover: 1,
                status: KittyDropStatus::Move,
            },
        );
        let first = outbox.take(1);
        assert_eq!(first.len(), 2);
        assert!(matches!(
            first[0].event,
            DndEvent::DropStatus {
                status: KittyDropStatus::Copy,
                ..
            }
        ));
        assert!(matches!(
            first[1].event,
            DndEvent::Read { generation: 4, .. }
        ));
        assert_eq!(outbox.take(2)[0].pane, 5);

        for _ in 0..4 {
            outbox.push(1, 3, data(7, 3 << 20));
        }
        let mut replies = 0;
        let mut events = 0;
        loop {
            let reply = outbox.take(1);
            if reply.is_empty() {
                break;
            }
            replies += 1;
            events += reply.len();
        }
        assert_eq!(events, 4);
        assert!(replies >= 2, "8 MiB budget splits 16 MiB of base64");

        outbox.detach(1);
        outbox.push(1, 3, copy());
        assert!(outbox.take(1).is_empty());
    }

    #[test]
    fn pre_sent_mime_data_is_reassembled_across_bounded_window_replies() {
        use crate::dnd::DndHub;
        let outbox = DndOutbox::default();
        outbox.attach(1);
        // Avoid a coverage counter update per byte while preserving the non-aligned pattern.
        const SIZE: usize = 8_000_000;
        let pattern: Vec<u8> = (0..251).collect();
        let mut bytes = pattern.repeat(SIZE.div_ceil(pattern.len()));
        bytes.truncate(SIZE);
        outbox.push(
            1,
            3,
            DndEvent::DragStart {
                generation: 2,
                gesture: 1,
                operations: 1,
                mimes: vec!["image/png".into(), "text/plain".into()],
                presented: vec![Some(DndBytes(bytes.clone())), Some(DndBytes(Vec::new()))],
                machine: None,
            },
        );
        let hub = DndHub::new(|| {});
        let mut replies = 0;
        loop {
            let reply = outbox.take(1);
            if reply.is_empty() {
                break;
            }
            assert!(
                reply
                    .iter()
                    .map(|item| payload_size(&item.event))
                    .sum::<usize>()
                    <= REPLY_BUDGET
            );
            for PaneDnd { pane, event } in reply {
                hub.deliver(pane, event);
            }
            replies += 1;
        }
        assert!(replies > 1);
        let mut pending = hub.take_ui();
        assert_eq!(pending.len(), 1);
        let (pane, DndEvent::DragStart { presented, .. }) = pending.pop().unwrap() else {
            panic!("expected a completed drag offer");
        };
        assert_eq!(pane, 3);
        assert_eq!(presented[0].as_ref().unwrap().0, bytes);
        assert!(presented[1].as_ref().unwrap().0.is_empty());
    }

    #[test]
    fn a_window_that_stops_polling_gets_its_drag_cancelled() {
        let outbox = DndOutbox::default();
        outbox.attach(1);
        for _ in 0..40 {
            outbox.push(1, 3, data(9, 3 << 20));
        }
        let mut last = None;
        loop {
            let reply = outbox.take(1);
            if reply.is_empty() {
                break;
            }
            last = reply.into_iter().last();
        }
        assert!(matches!(
            last.unwrap().event,
            DndEvent::DragCancelled { generation: 9 }
        ));
        outbox.push(1, 3, data(10, 10));
        assert_eq!(
            outbox.take(1).len(),
            1,
            "a drained queue accepts new transfers"
        );
    }
}
