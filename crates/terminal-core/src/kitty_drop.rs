//! kitty drag and drop protocol (OSC 72). The pane keeps the protocol state;
//! the GUI that owns the native drag supplies data and performs all file I/O.
#![forbid(unsafe_code)]

mod codec;
mod source;
#[cfg(test)]
mod tests;

pub use codec::DndBytes;
pub(crate) use codec::DropRequest;

use crate::{Shared, TerminalEvent, TerminalSession};
use anyhow::{Result, anyhow};
use codec::{Meta, data_records, error_payload, message, record};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Write as _,
    sync::{Arc, Weak, mpsc},
};

const URI_LIST: &str = "text/uri-list";
const MAX_LIST: usize = 1024 * 1024;
const MAX_MIMES: usize = 64;
/// Data requests a client may queue before the drop ends with `EMFILE`.
const MAX_OUTSTANDING: usize = 256;

/// Zero-based cell and physical pixel offsets in the target pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KittyDropPosition {
    pub col: u16,
    pub row: u16,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KittyDropStatus {
    /// Use the pane's ordinary file drop behavior.
    Disabled,
    /// The pane is registered and no native drop should take place.
    Reject,
    Copy,
    Move,
}

impl KittyDropStatus {
    /// The kitty operation number: 1 for copy and 2 for move.
    pub fn operation(self) -> u8 {
        match self {
            Self::Copy => 1,
            Self::Move => 2,
            _ => 0,
        }
    }
}

/// Selects one requested item: `x` and `y` as sent by the client, and the
/// directory `handle` (`Y`) for entries of a previously listed directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DndKey {
    pub x: i32,
    pub y: i32,
    pub handle: i32,
}

/// A request from the GUI that owns the native drag for one pane.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DndInput {
    /// The native drag is over the pane. `operations` is 1 copy, 2 move, 3 both.
    Hover {
        hover: u64,
        position: KittyDropPosition,
        mimes: Vec<String>,
        operations: u8,
    },
    Leave,
    /// An actual user drop. `machine` is the GUI machine id.
    Drop {
        transfer: u64,
        position: KittyDropPosition,
        mimes: Vec<String>,
        operations: u8,
        machine: String,
    },
    /// Data for a `Read` event: `kind` is `X` (0 file, 1 symlink, handle for a
    /// directory) and `link` is `T` for a symlink.
    ReadData {
        generation: u64,
        key: DndKey,
        kind: i32,
        link: Option<u8>,
        data: DndBytes,
        end: bool,
    },
    ReadError {
        generation: u64,
        key: DndKey,
        error: String,
    },
    /// A drag gesture started in the pane.
    Gesture {
        gesture: u64,
        position: KittyDropPosition,
    },
    CancelGesture {
        gesture: u64,
    },
    /// The native drag started, or the error that prevented it.
    Started {
        generation: u64,
        error: Option<String>,
    },
    Accepted {
        generation: u64,
        mime: u32,
    },
    Action {
        generation: u64,
        operation: u8,
    },
    Dropped {
        generation: u64,
    },
    RequestMime {
        generation: u64,
        index: u32,
    },
    /// Request the one-based `text/uri-list` entry from the client.
    RequestFile {
        generation: u64,
        index: u32,
    },
    /// The OS drag finished. `operation` is only set from the target's confirmation.
    Finished {
        generation: u64,
        cancelled: bool,
        operation: Option<u8>,
    },
    /// Abort the drag and report this error to the client.
    Failed {
        generation: u64,
        error: String,
    },
}

/// Pane events for the GUI that owns the drop or drag.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DndEvent {
    /// The client changed its answer to the current hover.
    DropStatus {
        hover: u64,
        status: KittyDropStatus,
    },
    DropStarted {
        transfer: u64,
        generation: u64,
    },
    DropRejected {
        transfer: u64,
    },
    /// The client requests data of an actual drop.
    Read {
        generation: u64,
        key: DndKey,
    },
    CloseDirectory {
        generation: u64,
        handle: i32,
    },
    /// The drop ended. `operation` 0 means cancelled.
    DropFinished {
        generation: u64,
        operation: u8,
    },
    /// The client requests a drag. Pre-sent data is indexed like `mimes`.
    DragStart {
        generation: u64,
        gesture: u64,
        operations: u8,
        mimes: Vec<String>,
        presented: Vec<Option<DndBytes>>,
        machine: Option<String>,
    },
    /// One fragment of pre-sent data crossing a named session connection.
    DragPresented {
        generation: u64,
        index: u32,
        data: DndBytes,
    },
    DragData {
        generation: u64,
        index: u32,
        data: DndBytes,
        end: bool,
    },
    DragFile {
        generation: u64,
        key: DndKey,
        kind: i32,
        link: Option<u8>,
        data: DndBytes,
        end: bool,
    },
    /// `index` is the MIME index for a data error, or `None` for an aborted drag.
    DragError {
        generation: u64,
        index: Option<i32>,
        error: String,
    },
    DragCancelled {
        generation: u64,
    },
    PaneEnded,
}

#[derive(Default, Clone)]
struct Registration {
    id: u32,
    machine: Option<String>,
}

struct Hover {
    owner: u64,
    hover: u64,
    position: KittyDropPosition,
    mimes: Vec<String>,
    operations: u8,
    reply: Option<(i64, Option<Vec<String>>)>,
}

impl Hover {
    fn status(&self) -> KittyDropStatus {
        let Some((operation, wanted)) = &self.reply else {
            return KittyDropStatus::Reject;
        };
        if wanted
            .as_ref()
            .is_some_and(|wanted| !wanted.iter().any(|mime| self.mimes.contains(mime)))
        {
            return KittyDropStatus::Reject;
        }
        match operation {
            1 if self.operations & 1 != 0 => KittyDropStatus::Copy,
            2 if self.operations & 2 != 0 => KittyDropStatus::Move,
            _ => KittyDropStatus::Reject,
        }
    }
}

struct Dropped {
    owner: u64,
    generation: u64,
    mimes: Vec<String>,
    remote: bool,
    uri_list_read: bool,
    outstanding: usize,
}

#[derive(Default)]
enum Target {
    #[default]
    Idle,
    Hover(Hover),
    Dropped(Dropped),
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

fn move_record(id: u32, kind: char, pos: KittyDropPosition, operation: u8, mimes: &str) -> Vec<u8> {
    let KittyDropPosition { col, row, x, y } = pos;
    message(
        id,
        format_args!("t={kind}:x={col}:y={row}:X={x}:Y={y}:o={operation}"),
        mimes,
    )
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
    /// Reset after RIS: the transfer ends while registrations remain.
    pub(crate) fn reset_transfer(&mut self) {
        self.end_drop(0);
        self.target = Target::Idle;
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

    fn end_drop(&mut self, operation: u8) {
        if let Target::Dropped(dropped) = std::mem::take(&mut self.target) {
            self.events.push((
                dropped.owner,
                DndEvent::DropFinished {
                    generation: dropped.generation,
                    operation,
                },
            ));
        }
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
                self.end_drop(0);
                self.target = Target::Idle;
                let machine = self.pending_machine.take();
                let previous = self.accept.take().and_then(|accept| accept.machine);
                self.accept = Some(Registration {
                    id,
                    machine: machine.or(previous),
                });
            }
            Some(b'A') if self.matches_client(id) => {
                self.end_drop(0);
                self.target = Target::Idle;
                self.accept = None;
            }
            Some(b'm') if self.matches_client(id) => {
                if let Target::Hover(hover) = &mut self.target {
                    let before = hover.status();
                    let wanted = if payload.is_empty() {
                        hover.reply.take().and_then(|(_, wanted)| wanted)
                    } else {
                        Some(mime_list(&payload)?)
                    };
                    hover.reply = Some((meta.op, wanted));
                    let status = hover.status();
                    if status != before {
                        self.events.push((
                            hover.owner,
                            DndEvent::DropStatus {
                                hover: hover.hover,
                                status,
                            },
                        ));
                    }
                }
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

    fn read(&mut self, meta: &Meta) -> Option<Vec<u8>> {
        let owned = self.matches_client(meta.id);
        let key = DndKey {
            x: meta.x as i32,
            y: meta.y as i32,
            handle: meta.big_y as i32,
        };
        let id = if owned { self.accept_id() } else { meta.id };
        let error = |error: &str| {
            let mut header = format!("t=R:x={}", key.x);
            if key.y != 0 {
                write!(header, ":y={}", key.y).unwrap();
            }
            if key.handle != 0 {
                write!(header, ":Y={}", key.handle).unwrap();
            }
            Some(message(id, format_args!("{header}"), error))
        };
        if !owned {
            return error("EPERM");
        }
        if key
            == (DndKey {
                x: 0,
                y: 0,
                handle: 0,
            })
        {
            // Finished reading: the operation the client performed, 0 when cancelled.
            let operation = u8::try_from(meta.op).ok().filter(|op| *op <= 2);
            self.end_drop(operation.unwrap_or(0));
            self.target = Target::Idle;
            return None;
        }
        let Target::Dropped(dropped) = &mut self.target else {
            return error("EPERM");
        };
        if key.x == 0 && key.y == 0 {
            self.events.push((
                dropped.owner,
                DndEvent::CloseDirectory {
                    generation: dropped.generation,
                    handle: key.handle,
                },
            ));
            return None;
        }
        if dropped.outstanding >= MAX_OUTSTANDING {
            let reply = error("EMFILE");
            self.end_drop(0);
            return reply;
        }
        if key.handle == 0 {
            let Some(mime) = usize::try_from(i64::from(key.x) - 1)
                .ok()
                .and_then(|index| dropped.mimes.get(index))
            else {
                return error("ENOENT");
            };
            if key.y < 0 {
                return error("EINVAL");
            }
            if key.y == 0 {
                dropped.uri_list_read |= mime == URI_LIST;
            } else if mime != URI_LIST || !dropped.uri_list_read {
                return error("EINVAL");
            }
        } else if key.x < 1 || key.y != 0 {
            return error("EINVAL");
        }
        dropped.outstanding += 1;
        self.events.push((
            dropped.owner,
            DndEvent::Read {
                generation: dropped.generation,
                key,
            },
        ));
        None
    }

    fn hover(
        &mut self,
        owner: u64,
        hover_id: u64,
        position: KittyDropPosition,
        mimes: Vec<String>,
        operations: u8,
    ) -> (KittyDropStatus, Option<Vec<u8>>) {
        if self.accept.is_none() {
            return (KittyDropStatus::Disabled, None);
        }
        let id = self.accept_id();
        match &mut self.target {
            Target::Hover(hover) if hover.owner != owner => (KittyDropStatus::Reject, None),
            Target::Hover(hover) if hover.hover == hover_id => {
                let changed_mimes = hover.mimes != mimes;
                let send =
                    changed_mimes || hover.position != position || hover.operations != operations;
                hover.position = position;
                hover.operations = operations;
                let list = if changed_mimes {
                    hover.mimes = mimes;
                    hover.mimes.join(" ")
                } else {
                    String::new()
                };
                let status = hover.status();
                (
                    status,
                    send.then(|| move_record(id, 'm', position, operations, &list)),
                )
            }
            _ => {
                // A new drag supersedes a drop the client never finished.
                self.end_drop(0);
                let event = move_record(id, 'm', position, operations, &mimes.join(" "));
                self.target = Target::Hover(Hover {
                    owner,
                    hover: hover_id,
                    position,
                    mimes,
                    operations,
                    reply: None,
                });
                (KittyDropStatus::Reject, Some(event))
            }
        }
    }

    fn leave(&mut self, owner: u64) -> Option<Vec<u8>> {
        match &self.target {
            Target::Hover(hover) if hover.owner == owner => {
                self.target = Target::Idle;
                Some(message(self.accept_id(), format_args!("t=m:x=-1:y=-1"), ""))
            }
            _ => None,
        }
    }

    fn drop(
        &mut self,
        owner: u64,
        transfer: u64,
        position: KittyDropPosition,
        mimes: Vec<String>,
        operations: u8,
        machine: &str,
    ) -> (KittyDropStatus, Option<Vec<u8>>) {
        let Some(accept) = &self.accept else {
            return (KittyDropStatus::Disabled, None);
        };
        // Judge the reply against the offer present at the moment of release.
        let status = match &self.target {
            Target::Hover(hover) if hover.owner == owner => Hover {
                owner,
                hover: hover.hover,
                position,
                mimes: mimes.clone(),
                operations,
                reply: hover.reply.clone(),
            }
            .status(),
            _ => KittyDropStatus::Reject,
        };
        if matches!(status, KittyDropStatus::Reject) || mimes.is_empty() {
            return (KittyDropStatus::Reject, self.leave(owner));
        }
        // A different or unknown machine id version means the client is remote.
        let remote = accept
            .machine
            .as_deref()
            .is_some_and(|client| client != machine);
        let id = accept.id;
        self.generation += 1;
        let event = move_record(id, 'M', position, status.operation(), &mimes.join(" "));
        self.target = Target::Dropped(Dropped {
            owner,
            generation: self.generation,
            mimes,
            remote,
            uri_list_read: false,
            outstanding: 0,
        });
        self.events.push((
            owner,
            DndEvent::DropStarted {
                transfer,
                generation: self.generation,
            },
        ));
        (status, Some(event))
    }

    fn read_reply(&mut self, input: DndInput) -> Option<Vec<u8>> {
        let id = self.accept_id();
        let Target::Dropped(dropped) = &mut self.target else {
            return None;
        };
        let (generation, key, end) = match &input {
            DndInput::ReadData {
                generation,
                key,
                end,
                ..
            } => (*generation, *key, *end),
            DndInput::ReadError {
                generation, key, ..
            } => (*generation, *key, true),
            _ => return None,
        };
        if generation != dropped.generation {
            return None;
        }
        if end {
            dropped.outstanding = dropped.outstanding.saturating_sub(1);
        }
        let mut output = String::new();
        let mut header = format!("x={}:y={}:Y={}", key.x, key.y, key.handle);
        match input {
            DndInput::ReadData {
                kind, link, data, ..
            } => {
                let remote_list = key.y == 0
                    && key.handle == 0
                    && dropped.remote
                    && usize::try_from(i64::from(key.x) - 1)
                        .ok()
                        .and_then(|index| dropped.mimes.get(index))
                        .is_some_and(|mime| mime == URI_LIST);
                let kind = if remote_list { 1 } else { kind };
                write!(header, ":X={kind}").unwrap();
                if let Some(link) = link.filter(|link| *link != 0) {
                    write!(header, ":T={link}").unwrap();
                }
                data_records(&mut output, id, &format!("t=r:{header}"), &data.0, end);
            }
            DndInput::ReadError { error, .. } => {
                record(
                    &mut output,
                    id,
                    format_args!("t=R:{header}"),
                    &error_payload(&error),
                );
                self.end_drop(0);
            }
            _ => unreachable!(),
        }
        Some(output.into_bytes())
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
