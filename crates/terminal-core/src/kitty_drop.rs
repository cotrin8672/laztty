//! kitty drag and drop protocol (OSC 72). The pane keeps the protocol state;
//! the GUI that owns the native drag supplies data and performs all file I/O.
#![forbid(unsafe_code)]

mod codec;
mod port;
mod source;
mod target;
#[cfg(test)]
mod tests;
mod types;

pub use codec::DndBytes;
pub(crate) use codec::DropRequest;
pub use port::KittyDndPort;
pub use types::{DndEvent, DndInput, DndKey, KittyDropPosition, KittyDropStatus};

use codec::{Meta, message};
use target::Target;
#[cfg(test)]
use target::{MAX_OUTSTANDING, URI_LIST};

const MAX_LIST: usize = 1024 * 1024;
const MAX_MIMES: usize = 64;

#[derive(Default, Clone)]
struct Registration {
    id: u32,
    machine: Option<String>,
}

/// Text payload of a record chain, or the metadata of a chained data stream.
struct Chain {
    meta: Meta,
    text: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct KittyDrop {
    accept: Option<Registration>,
    pending_machine: Option<String>,
    target: Target,
    generation: u64,
    chain: Option<Chain>,
    source: source::Source,
    events: Vec<(u64, DndEvent)>,
}

fn mime_list(payload: &[u8]) -> Option<Vec<String>> {
    let text = std::str::from_utf8(payload).ok()?;
    let mimes: Vec<String> = text.split_ascii_whitespace().map(str::to_owned).collect();
    (mimes.len() <= MAX_MIMES).then_some(mimes)
}

fn is_data(meta: &Meta) -> bool {
    matches!(meta.kind, Some(b'p' | b'k')) || (meta.kind == Some(b'e') && meta.has_y)
}

impl KittyDrop {
    fn reset_target(&mut self) {
        // The attached window can receive Drop without another DragOver.
        // Revoke its cached answer as soon as this negotiation ends.
        if let Target::Hover(hover) = &self.target {
            self.events.push((
                hover.owner,
                DndEvent::DropStatus {
                    hover: hover.hover,
                    status: KittyDropStatus::Reject,
                },
            ));
        }
        self.end_drop(0);
    }

    /// Reset after RIS: the transfer ends while registrations remain.
    pub(crate) fn reset_transfer(&mut self) {
        self.reset_target();
        self.chain = None;
        self.source.reset(&mut self.events);
    }

    pub(crate) fn take_events(&mut self) -> Vec<(u64, DndEvent)> {
        std::mem::take(&mut self.events)
    }

    fn accept_id(&self) -> u32 {
        self.accept.as_ref().map_or(0, |accept| accept.id)
    }

    fn matches_client(&self, id: u32) -> bool {
        self.accept
            .as_ref()
            .is_some_and(|accept| id == 0 || id == accept.id)
    }

    /// Process one client record and append any immediate replies.
    pub(crate) fn respond(&mut self, request: DropRequest, replies: &mut Vec<Vec<u8>>) {
        let in_progress = matches!(self.target, Target::Dropped(_));
        let reply = self.command(request);
        if in_progress && !matches!(self.target, Target::Dropped(_)) {
            Self::discard_unwritten_data(replies);
        }
        replies.extend(reply);
    }

    pub(crate) fn discard_unwritten_data(replies: &mut Vec<Vec<u8>>) {
        replies.retain(|reply| {
            !reply.starts_with(b"\x1b]72;t=r:") && !reply.starts_with(b"\x1b]72;t=R:")
        });
    }

    fn command(&mut self, request: DropRequest) -> Option<Vec<u8>> {
        let DropRequest { meta, payload } = request;
        if matches!(meta.kind, Some(b'q')) {
            // A query may appear inside a chain and does not interrupt it.
            return Some(message(meta.id, format_args!("t=q"), ""));
        }
        let meta = match self.chain.take() {
            Some(chain)
                if meta.kind.is_none_or(|kind| chain.meta.kind == Some(kind))
                    && (meta.id == 0 || meta.id == chain.meta.id) =>
            {
                let mut first = chain.meta;
                first.more = meta.more;
                if is_data(&first) {
                    if meta.more {
                        self.chain = Some(Chain {
                            meta: first.clone(),
                            text: Vec::new(),
                        });
                    }
                    return self.data(first, &payload);
                }
                let mut text = chain.text;
                if text.len() + payload.len() > MAX_LIST {
                    return None;
                }
                text.extend_from_slice(&payload);
                if first.more {
                    self.chain = Some(Chain { meta: first, text });
                    return None;
                }
                return self.dispatch(first, text);
            }
            // Any other record ends an interrupted chain.
            _ => {
                let mut meta = meta;
                meta.kind.get_or_insert(b'a');
                meta
            }
        };
        if is_data(&meta) {
            if meta.more {
                self.chain = Some(Chain {
                    meta: meta.clone(),
                    text: Vec::new(),
                });
            }
            return self.data(meta, &payload);
        }
        if meta.more {
            self.chain = Some(Chain {
                meta,
                text: payload,
            });
            return None;
        }
        self.dispatch(meta, payload)
    }

    fn data(&mut self, meta: Meta, payload: &[u8]) -> Option<Vec<u8>> {
        self.source.data(&meta, payload, &mut self.events)
    }

    fn dispatch(&mut self, meta: Meta, payload: Vec<u8>) -> Option<Vec<u8>> {
        let id = meta.id;
        match meta.kind {
            Some(b'a') if meta.x == 1 => {
                // The machine id may be sent without changing registration.
                let machine = std::str::from_utf8(&payload).ok()?.trim().to_owned();
                if let Some(accept) = &mut self.accept {
                    accept.machine = Some(machine);
                } else {
                    self.pending_machine = Some(machine);
                }
            }
            Some(b'a') if meta.x == 0 => {
                self.reset_target();
                let machine = self.pending_machine.take();
                let previous = self.accept.take().and_then(|accept| accept.machine);
                self.accept = Some(Registration {
                    id,
                    machine: machine.or(previous),
                });
            }
            Some(b'A') if self.matches_client(id) => {
                self.reset_target();
                self.accept = None;
            }
            Some(b'm') if self.matches_client(id) => {
                self.handle_hover_reply(&meta, &payload);
            }
            Some(b'r') => return self.read(&meta),
            Some(b'o' | b'p' | b'P' | b'E') => {
                return self.source.command(&meta, payload, &mut self.events);
            }
            Some(b'e') => return self.source.command(&meta, payload, &mut self.events),
            _ => {}
        }
        None
    }

    /// Release everything bound to an attachment that disconnected.
    fn detach(&mut self, owner: u64) -> Vec<Vec<u8>> {
        let mut replies = Vec::new();
        replies.extend(self.leave(owner));
        if matches!(&self.target, Target::Dropped(dropped) if dropped.owner == owner) {
            self.target = Target::Idle;
        }
        replies.extend(self.source.detach(owner));
        replies
    }

    pub(crate) fn input(&mut self, owner: u64, input: DndInput) -> (KittyDropStatus, Vec<Vec<u8>>) {
        let mut status = KittyDropStatus::Disabled;
        let replies = match input {
            DndInput::Hover {
                hover: hover_id,
                position,
                mimes,
                operations,
            } => {
                let (hover, reply) = self.hover(owner, hover_id, position, mimes, operations & 3);
                status = hover;
                self.events.push((
                    owner,
                    DndEvent::DropStatus {
                        hover: hover_id,
                        status,
                    },
                ));
                reply.into_iter().collect()
            }
            DndInput::Leave => self.leave(owner).into_iter().collect(),
            DndInput::Drop {
                transfer,
                position,
                mimes,
                operations,
                machine,
            } => {
                let (dropped, reply) =
                    self.drop(owner, transfer, position, mimes, operations & 3, &machine);
                status = dropped;
                if status.operation() == 0 {
                    self.events
                        .push((owner, DndEvent::DropRejected { transfer }));
                }
                reply.into_iter().collect()
            }
            input @ (DndInput::ReadData { .. } | DndInput::ReadError { .. }) => {
                if !matches!(&self.target, Target::Dropped(dropped) if dropped.owner == owner) {
                    return (status, Vec::new());
                }
                self.read_reply(input).into_iter().collect()
            }
            input => {
                let (offered, replies) = self.source.input(owner, input, &mut self.events);
                if offered {
                    status = KittyDropStatus::Copy;
                }
                replies
            }
        };
        (status, replies)
    }
}
