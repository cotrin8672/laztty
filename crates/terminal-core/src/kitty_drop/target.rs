//! Incoming drops into the pane: hover negotiation, release, and client reads.
#![forbid(unsafe_code)]

use super::{
    DndEvent, DndInput, DndKey, KittyDrop, KittyDropPosition, KittyDropStatus,
    codec::{Meta, data_records, error_payload, message, record},
    mime_list,
};
use std::fmt::Write as _;

pub(super) const URI_LIST: &str = "text/uri-list";
/// Data requests a client may queue before the drop ends with `EMFILE`.
pub(super) const MAX_OUTSTANDING: usize = 256;

pub(super) struct Hover {
    pub(super) owner: u64,
    pub(super) hover: u64,
    pub(super) position: KittyDropPosition,
    pub(super) mimes: Vec<String>,
    pub(super) operations: u8,
    pub(super) reply: Option<(i64, Option<Vec<String>>)>,
}

impl Hover {
    pub(super) fn status(&self) -> KittyDropStatus {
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

pub(super) struct Dropped {
    pub(super) owner: u64,
    pub(super) generation: u64,
    pub(super) mimes: Vec<String>,
    pub(super) remote: bool,
    pub(super) uri_list_read: bool,
    pub(super) outstanding: usize,
}

#[derive(Default)]
pub(super) enum Target {
    #[default]
    Idle,
    Hover(Hover),
    Dropped(Dropped),
}

fn move_record(id: u32, kind: char, pos: KittyDropPosition, operation: u8, mimes: &str) -> Vec<u8> {
    let KittyDropPosition { col, row, x, y } = pos;
    message(
        id,
        format_args!("t={kind}:x={col}:y={row}:X={x}:Y={y}:o={operation}"),
        mimes,
    )
}

impl KittyDrop {
    pub(super) fn end_drop(&mut self, operation: u8) {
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

    pub(super) fn handle_hover_reply(&mut self, meta: &Meta, payload: &[u8]) {
        if let Target::Hover(hover) = &mut self.target {
            let before = hover.status();
            let wanted = if payload.is_empty() {
                hover.reply.take().and_then(|(_, wanted)| wanted)
            } else {
                let Some(mimes) = mime_list(payload) else {
                    return;
                };
                Some(mimes)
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

    pub(super) fn read(&mut self, meta: &Meta) -> Option<Vec<u8>> {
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

    pub(super) fn hover(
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

    pub(super) fn leave(&mut self, owner: u64) -> Option<Vec<u8>> {
        match &self.target {
            Target::Hover(hover) if hover.owner == owner => {
                self.target = Target::Idle;
                Some(message(self.accept_id(), format_args!("t=m:x=-1:y=-1"), ""))
            }
            _ => None,
        }
    }

    pub(super) fn drop(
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

    pub(super) fn read_reply(&mut self, input: DndInput) -> Option<Vec<u8>> {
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
}
