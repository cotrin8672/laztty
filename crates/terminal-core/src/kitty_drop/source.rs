//! Drags that start in the pane: offers, pre-sent data and data the OS requests.
use super::{
    DndBytes, DndEvent, DndInput, DndKey, KittyDropPosition, Registration,
    codec::{Base64Stream, Meta, error_payload, message},
    mime_list,
};

/// Pre-sent MIME data that must be accepted before `EFBIG`.
const MAX_PRESENTED: usize = 64 << 20;
const MAX_IMAGES: usize = 16 << 20;

#[derive(Default)]
enum State {
    #[default]
    Idle,
    /// The terminal sent `t=o` for a gesture of this owner.
    Offered {
        owner: u64,
        gesture: u64,
    },
    Preparing {
        owner: u64,
        gesture: u64,
        operations: u8,
        mimes: Vec<String>,
        buffers: Vec<Option<Vec<u8>>>,
        complete: Vec<bool>,
        total: usize,
    },
    /// The GUI received the start request and must answer before the client sends data.
    Started {
        owner: u64,
        gesture: u64,
        generation: u64,
    },
    Dragging {
        owner: u64,
        generation: u64,
    },
}

#[derive(Default)]
pub(super) struct Source {
    offer: Option<Registration>,
    state: State,
    generation: u64,
    stream: Option<((u8, i64, i64, i64), Base64Stream)>,
}

impl Source {
    fn id(&self) -> u32 {
        self.offer.as_ref().map_or(0, |offer| offer.id)
    }

    fn error(&self, error: &str) -> Option<Vec<u8>> {
        Some(message(
            self.id(),
            format_args!("t=E"),
            &error_payload(error),
        ))
    }

    fn active(&self) -> Option<(u64, u64)> {
        match self.state {
            State::Started {
                owner, generation, ..
            }
            | State::Dragging { owner, generation } => Some((owner, generation)),
            _ => None,
        }
    }

    /// End the drag and tell its GUI to stop the native drag as well.
    fn cancel(&mut self, events: &mut Vec<(u64, DndEvent)>) {
        if let Some((owner, generation)) = self.active() {
            events.push((owner, DndEvent::DragCancelled { generation }));
        }
        self.state = State::Idle;
        self.stream = None;
    }

    pub(super) fn reset(&mut self, events: &mut Vec<(u64, DndEvent)>) {
        self.cancel(events);
    }

    pub(super) fn detach(&mut self, owner: u64) -> Vec<Vec<u8>> {
        let reply = match self.state {
            State::Started { owner: o, .. } | State::Dragging { owner: o, .. } if o == owner => {
                Some(message(self.id(), format_args!("t=e:x=4:y=1"), ""))
            }
            State::Offered { owner: o, .. } | State::Preparing { owner: o, .. } if o == owner => {
                self.error("EPERM")
            }
            _ => return Vec::new(),
        };
        self.state = State::Idle;
        self.stream = None;
        reply.into_iter().collect()
    }

    fn decode(&mut self, meta: &Meta, payload: &[u8], end: bool) -> Option<Vec<u8>> {
        let key = (meta.kind.unwrap_or(0), meta.x, meta.y, meta.big_y);
        if self
            .stream
            .as_ref()
            .is_none_or(|(current, _)| *current != key)
        {
            self.stream = Some((key, Base64Stream::default()));
        }
        let (_, stream) = self.stream.as_mut().unwrap();
        let data = stream.push(payload, end);
        if end || data.is_none() {
            self.stream = None;
        }
        data
    }

    /// One base64 record of `t=p`, `t=e` or `t=k`. Empty `m=0` ends the item.
    pub(super) fn data(
        &mut self,
        meta: &Meta,
        payload: &[u8],
        events: &mut Vec<(u64, DndEvent)>,
    ) -> Option<Vec<u8>> {
        if meta.id != 0 && meta.id != self.id() {
            return None;
        }
        let end = !meta.more && payload.is_empty();
        match (meta.kind, &self.state) {
            (Some(b'p'), State::Preparing { .. }) => {
                let Some(data) = self.decode(meta, payload, end) else {
                    self.state = State::Idle;
                    return self.error("EINVAL");
                };
                let State::Preparing {
                    buffers,
                    complete,
                    total,
                    ..
                } = &mut self.state
                else {
                    unreachable!()
                };
                *total += data.len();
                let limit = if meta.x < 0 {
                    MAX_PRESENTED + MAX_IMAGES
                } else {
                    MAX_PRESENTED
                };
                if *total > limit {
                    self.state = State::Idle;
                    self.stream = None;
                    return self.error("EFBIG");
                }
                // Drag images are accepted but not shown by the native drag.
                if let Ok(index) = usize::try_from(meta.x) {
                    let Some(buffer) = buffers.get_mut(index) else {
                        self.state = State::Idle;
                        return self.error("EINVAL");
                    };
                    buffer.get_or_insert_default().extend(data);
                    if end {
                        complete[index] = true;
                    }
                }
                None
            }
            (Some(b'e' | b'k'), State::Dragging { generation, .. }) => {
                let generation = *generation;
                let owner = self.active().unwrap().0;
                let Some(data) = self.decode(meta, payload, end) else {
                    events.push((
                        owner,
                        DndEvent::DragError {
                            generation,
                            index: None,
                            error: "EINVAL".into(),
                        },
                    ));
                    return None;
                };
                let event = if meta.kind == Some(b'e') {
                    let Ok(index) = u32::try_from(meta.y) else {
                        return None;
                    };
                    DndEvent::DragData {
                        generation,
                        index,
                        data: DndBytes(data),
                        end,
                    }
                } else {
                    DndEvent::DragFile {
                        generation,
                        key: DndKey {
                            x: meta.x as i32,
                            y: meta.y as i32,
                            handle: meta.big_y as i32,
                        },
                        kind: meta.big_x as i32,
                        link: meta.link.and_then(|link| u8::try_from(link).ok()),
                        data: DndBytes(data),
                        end,
                    }
                };
                events.push((owner, event));
                None
            }
            (Some(b'e' | b'k'), _) => {
                // Drag data before the terminal answered `t=E;OK`.
                let error = self.error("EINVAL");
                self.cancel(events);
                error
            }
            _ => None,
        }
    }

    pub(super) fn command(
        &mut self,
        meta: &Meta,
        payload: Vec<u8>,
        events: &mut Vec<(u64, DndEvent)>,
    ) -> Option<Vec<u8>> {
        if !(meta.kind == Some(b'o') && meta.x == 1) && meta.id != 0 && meta.id != self.id() {
            return None;
        }
        match meta.kind? {
            b'o' if meta.x == 1 => {
                let machine = String::from_utf8(payload).ok()?.trim().to_owned();
                if self.offer.as_ref().is_some_and(|offer| offer.id != meta.id) {
                    self.cancel(events);
                }
                self.offer = Some(Registration {
                    id: meta.id,
                    machine: (!machine.is_empty()).then_some(machine),
                });
                None
            }
            b'o' if meta.x == 2 => {
                self.cancel(events);
                self.offer = None;
                None
            }
            b'o' => {
                let State::Offered { owner, gesture } = self.state else {
                    return self.error("EPERM");
                };
                let Some(mimes) = mime_list(&payload).filter(|mimes| !mimes.is_empty()) else {
                    self.state = State::Idle;
                    return self.error("EFBIG");
                };
                let operations = u8::try_from(meta.op & 3).unwrap_or(0);
                if operations == 0 {
                    self.state = State::Idle;
                    return self.error("EINVAL");
                }
                self.state = State::Preparing {
                    owner,
                    gesture,
                    operations,
                    buffers: vec![None; mimes.len()],
                    complete: vec![false; mimes.len()],
                    mimes,
                    total: 0,
                };
                None
            }
            b'P' if meta.x == -1 => {
                let State::Preparing { .. } = self.state else {
                    return self.error("EPERM");
                };
                let State::Preparing {
                    owner,
                    gesture,
                    operations,
                    mimes,
                    buffers,
                    complete,
                    ..
                } = std::mem::take(&mut self.state)
                else {
                    unreachable!()
                };
                self.generation += 1;
                let presented = buffers
                    .into_iter()
                    .zip(complete)
                    .map(|(data, complete)| data.filter(|_| complete).map(DndBytes))
                    .collect();
                events.push((
                    owner,
                    DndEvent::DragStart {
                        generation: self.generation,
                        gesture,
                        operations,
                        mimes,
                        presented,
                        machine: self.offer.as_ref().and_then(|offer| offer.machine.clone()),
                    },
                ));
                self.state = State::Started {
                    owner,
                    gesture,
                    generation: self.generation,
                };
                None
            }
            // Changing the drag image has no effect on the native drag.
            b'P' => None,
            b'E' => match self.state {
                State::Dragging { owner, generation } => {
                    let error = String::from_utf8_lossy(&payload).into_owned();
                    if meta.has_y && meta.y == -1 {
                        events.push((owner, DndEvent::DragCancelled { generation }));
                    } else {
                        events.push((
                            owner,
                            DndEvent::DragError {
                                generation,
                                index: meta.has_y.then_some(meta.y as i32),
                                error,
                            },
                        ));
                    }
                    None
                }
                State::Idle => None,
                _ => {
                    let error = self.error("EINVAL");
                    self.cancel(events);
                    error
                }
            },
            b'e' => match self.state {
                State::Dragging { .. } | State::Idle => None,
                _ => {
                    let error = self.error("EINVAL");
                    self.cancel(events);
                    error
                }
            },
            _ => None,
        }
    }

    /// GUI requests. Returns whether a drag gesture was offered to the client.
    pub(super) fn input(
        &mut self,
        owner: u64,
        input: DndInput,
        events: &mut Vec<(u64, DndEvent)>,
    ) -> (bool, Vec<Vec<u8>>) {
        let id = self.id();
        if let DndInput::Gesture { gesture, position } = input {
            let available = self.offer.is_some()
                && match self.state {
                    State::Idle => true,
                    State::Offered { owner: o, .. } => o == owner,
                    _ => false,
                };
            if !available {
                return (false, Vec::new());
            }
            let KittyDropPosition { col, row, x, y } = position;
            self.state = State::Offered { owner, gesture };
            let offer = message(id, format_args!("t=o:x={col}:y={row}:X={x}:Y={y}"), "");
            return (true, vec![offer]);
        }
        if let DndInput::CancelGesture { gesture } = input {
            let owns_gesture = match self.state {
                State::Offered {
                    owner: o,
                    gesture: g,
                }
                | State::Preparing {
                    owner: o,
                    gesture: g,
                    ..
                }
                | State::Started {
                    owner: o,
                    gesture: g,
                    ..
                } => (o, g) == (owner, gesture),
                _ => false,
            };
            if !owns_gesture {
                return (false, Vec::new());
            }
            self.cancel(events);
            return (false, self.error("EPERM").into_iter().collect());
        }
        let generation = match &input {
            DndInput::Started { generation, .. }
            | DndInput::Accepted { generation, .. }
            | DndInput::Action { generation, .. }
            | DndInput::Dropped { generation }
            | DndInput::RequestMime { generation, .. }
            | DndInput::RequestFile { generation, .. }
            | DndInput::Finished { generation, .. }
            | DndInput::Failed { generation, .. } => *generation,
            _ => return (false, Vec::new()),
        };
        if self.active() != Some((owner, generation)) {
            return (false, Vec::new());
        }
        let started = matches!(self.state, State::Started { .. });
        let reply = match input {
            DndInput::Started { error: None, .. } if started => {
                self.state = State::Dragging { owner, generation };
                message(id, format_args!("t=E"), "OK")
            }
            DndInput::Started {
                error: Some(error), ..
            }
            | DndInput::Failed { error, .. } => {
                self.state = State::Idle;
                self.stream = None;
                message(id, format_args!("t=E"), &error_payload(&error))
            }
            _ if started => return (false, Vec::new()),
            DndInput::Accepted { mime, .. } => message(id, format_args!("t=e:x=1:y={mime}"), ""),
            DndInput::Action { operation, .. } => {
                message(id, format_args!("t=e:x=2:o={operation}"), "")
            }
            DndInput::Dropped { .. } => message(id, format_args!("t=e:x=3"), ""),
            DndInput::RequestMime { index, .. } => {
                message(id, format_args!("t=e:x=5:y={index}"), "")
            }
            DndInput::RequestFile { index, .. } => message(id, format_args!("t=k:x={index}"), ""),
            DndInput::Finished {
                cancelled,
                operation,
                ..
            } => {
                self.state = State::Idle;
                self.stream = None;
                match operation.filter(|_| !cancelled) {
                    Some(operation) => message(id, format_args!("t=e:x=4:y=0:o={operation}"), ""),
                    None => message(id, format_args!("t=e:x=4:y={}", u8::from(cancelled)), ""),
                }
            }
            _ => return (false, Vec::new()),
        };
        (false, vec![reply])
    }
}
