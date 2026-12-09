#![forbid(unsafe_code)]

use crate::TerminalSession;
use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use std::{fmt, fmt::Write as _, path::PathBuf};
use url::Url;

const URI_LIST: &str = "text/uri-list";
const MAX_PAYLOAD: usize = 4096;
const MAX_LIST: usize = 1024 * 1024;
// Keep the encoded URI list within the receive cap used by Yazi.
const MAX_URI_BYTES: usize = MAX_LIST / 4 * 3;

/// Zero-based cell and physical pixel offsets in the target pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyDropPosition {
    pub col: u16,
    pub row: u16,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KittyDropStatus {
    /// Use the pane's ordinary file drop behavior.
    Disabled,
    /// The pane is registered and no native copy should take place.
    Reject,
    Copy,
}

#[derive(Default)]
struct Metadata {
    kind: Option<u8>,
    more: bool,
    id: u32,
    operation: u32,
    x: i32,
    y: i32,
    directory: i32,
}

pub(crate) struct DropRequest {
    meta: Metadata,
    payload: Vec<u8>,
}

impl DropRequest {
    pub(crate) fn parse(fields: &[u8], payload: &[u8]) -> Option<Self> {
        if fields.len() > 96 || payload.len() > MAX_PAYLOAD {
            return None;
        }
        let mut meta = Metadata::default();
        for field in std::str::from_utf8(fields).ok()?.split(':') {
            let (key, value) = field.split_once('=')?;
            match (key, value.as_bytes()) {
                ("t", [kind]) if kind.is_ascii_alphabetic() => meta.kind = Some(*kind),
                ("m", b"0" | b"1") => meta.more = value == "1",
                ("i", _) => meta.id = value.parse().ok()?,
                ("o", _) => meta.operation = value.parse().ok()?,
                ("x", _) => meta.x = value.parse().ok()?,
                ("y", _) => meta.y = value.parse().ok()?,
                ("X", _) => {
                    value.parse::<i32>().ok()?;
                }
                ("Y", _) => meta.directory = value.parse().ok()?,
                _ => return None,
            }
        }
        Some(Self {
            meta,
            payload: payload.to_vec(),
        })
    }
}

struct Hover {
    position: KittyDropPosition,
    copy: bool,
    uri_list: bool,
}

#[derive(Default)]
enum Transfer {
    #[default]
    Idle,
    Hover(Hover),
    Dropped {
        uris: String,
        remaining: usize,
    },
}

#[derive(Default)]
pub(crate) struct KittyDrop {
    client: Option<u32>,
    transfer: Transfer,
    fragments: Option<DropRequest>,
}

fn record(output: &mut String, id: u32, meta: fmt::Arguments<'_>, payload: &str) {
    write!(output, "\x1b]72;{meta}").unwrap();
    if id != 0 {
        write!(output, ":i={id}").unwrap();
    }
    write!(output, ";{payload}\x1b\\").unwrap();
}

fn message(id: u32, meta: fmt::Arguments<'_>, payload: &str) -> Vec<u8> {
    let mut bytes = String::new();
    record(&mut bytes, id, meta, payload);
    bytes.into_bytes()
}

fn move_record(id: u32, kind: char, pos: KittyDropPosition, mimes: &str) -> Vec<u8> {
    let KittyDropPosition { col, row, x, y } = pos;
    message(
        id,
        format_args!("t={kind}:x={col}:y={row}:X={x}:Y={y}:o=1"),
        mimes,
    )
}

fn offer_uris(paths: &[PathBuf]) -> Option<String> {
    let mut uris = String::new();
    for path in paths {
        let url = Url::from_file_path(path).ok()?;
        if uris.len() + url.as_str().len() + 2 > MAX_URI_BYTES {
            return None;
        }
        uris.push_str(url.as_str());
        uris.push_str("\r\n");
    }
    (!uris.is_empty()).then_some(uris)
}

impl KittyDrop {
    pub(crate) fn reset_transfer(&mut self) {
        self.transfer = Transfer::Idle;
        self.fragments = None;
    }

    fn matches_client(&self, id: u32) -> bool {
        self.client.is_some_and(|client| id == 0 || id == client)
    }

    fn command(&mut self, mut request: DropRequest) -> Option<Vec<u8>> {
        let Metadata { kind, id, .. } = request.meta;
        match kind {
            Some(b'q') => return Some(message(id, format_args!("t=q"), "")),
            Some(b'A') if self.matches_client(id) => {
                *self = Self::default();
                return None;
            }
            _ => {}
        }

        if let Some(mut first) = self.fragments.take() {
            if kind.is_some_and(|kind| first.meta.kind != Some(kind))
                || (id != 0 && id != first.meta.id)
                || first.payload.len() + request.payload.len() > MAX_LIST
            {
                return None;
            }
            first.payload.append(&mut request.payload);
            first.meta.more = request.meta.more;
            request = first;
        }

        let Metadata {
            kind,
            more,
            id,
            operation,
            x,
            ..
        } = request.meta;
        if more {
            match kind {
                Some(b'a') if x == 0 => {
                    self.reset_transfer();
                    self.fragments = Some(request);
                }
                Some(b'm') if self.matches_client(id) => {
                    if let Transfer::Hover(hover) = &mut self.transfer {
                        hover.copy = false;
                        self.fragments = Some(request);
                    }
                }
                _ => {}
            }
            return None;
        }
        match kind {
            Some(b'a') if x == 0 => {
                self.reset_transfer();
                self.client = Some(id);
            }
            Some(b'm') if self.matches_client(id) => {
                if let Transfer::Hover(hover) = &mut self.transfer {
                    hover.copy = operation == 1;
                    if !request.payload.is_empty() {
                        hover.uri_list = request
                            .payload
                            .split(u8::is_ascii_whitespace)
                            .any(|mime| mime.eq_ignore_ascii_case(URI_LIST.as_bytes()));
                    }
                }
            }
            Some(b'r') => return self.read(&request.meta),
            Some(b'o') if x == 0 => return Some(message(id, format_args!("t=E"), "EPERM")),
            Some(b'p' | b'P') => return Some(message(id, format_args!("t=E"), "EPERM")),
            _ => {}
        }
        None
    }

    pub(crate) fn respond(&mut self, request: DropRequest, replies: &mut Vec<Vec<u8>>) {
        let in_progress = matches!(self.transfer, Transfer::Dropped { .. });
        let reply = self.command(request);
        if in_progress && !matches!(self.transfer, Transfer::Dropped { .. }) {
            Self::discard_unwritten_data(replies);
        }
        replies.extend(reply);
    }

    pub(crate) fn discard_unwritten_data(replies: &mut Vec<Vec<u8>>) {
        // One queued buffer contains all parts of a URI-list response.
        replies.retain(|reply| !reply.starts_with(b"\x1b]72;t=r:"));
    }

    fn read(&mut self, meta: &Metadata) -> Option<Vec<u8>> {
        let Metadata {
            id,
            x,
            y,
            directory,
            ..
        } = *meta;
        let owned = self.matches_client(id);
        if x == 0 && y == 0 && directory == 0 {
            if owned {
                self.reset_transfer();
            }
            return None;
        }
        let error = if owned {
            match &mut self.transfer {
                Transfer::Dropped { uris, remaining } if x == 1 && y == 0 && directory == 0 => {
                    if uris.len() <= *remaining {
                        *remaining -= uris.len();
                        let mut reply = String::new();
                        let id = self.client.unwrap_or(0);
                        for chunk in uris.as_bytes().chunks(MAX_PAYLOAD / 4 * 3) {
                            record(
                                &mut reply,
                                id,
                                format_args!("t=r:x=1:y=0:X=0:Y=0:m=1"),
                                &STANDARD_NO_PAD.encode(chunk),
                            );
                        }
                        record(&mut reply, id, format_args!("t=r:x=1:y=0:X=0:Y=0:m=0"), "");
                        return Some(reply.into_bytes());
                    }
                    "EMFILE"
                }
                Transfer::Dropped { .. } if y != 0 || directory != 0 => "EINVAL",
                Transfer::Dropped { .. } => "ENOENT",
                _ => "EPERM",
            }
        } else {
            "EPERM"
        };
        let id = if owned { self.client.unwrap_or(0) } else { id };
        if owned && matches!(self.transfer, Transfer::Dropped { .. }) {
            self.reset_transfer();
        }
        let mut header = format!("t=R:x={x}");
        if y != 0 {
            write!(header, ":y={y}").unwrap();
        }
        if directory != 0 {
            write!(header, ":Y={directory}").unwrap();
        }
        Some(message(id, format_args!("{header}"), error))
    }

    fn moved(&mut self, position: KittyDropPosition) -> (KittyDropStatus, Option<Vec<u8>>) {
        let Some(id) = self.client else {
            return (KittyDropStatus::Disabled, None);
        };
        let Transfer::Hover(hover) = &mut self.transfer else {
            self.transfer = Transfer::Hover(Hover {
                position,
                copy: false,
                uri_list: true,
            });
            return (
                KittyDropStatus::Reject,
                Some(move_record(id, 'm', position, URI_LIST)),
            );
        };
        let moved = hover.position != position;
        hover.position = position;
        let status = if hover.copy && hover.uri_list {
            KittyDropStatus::Copy
        } else {
            KittyDropStatus::Reject
        };
        (status, moved.then(|| move_record(id, 'm', position, "")))
    }

    fn left(&mut self) -> Option<Vec<u8>> {
        let id = self.client?;
        if matches!(self.transfer, Transfer::Hover(_)) {
            self.reset_transfer();
            Some(message(id, format_args!("t=m:x=-1:y=-1"), ""))
        } else {
            None
        }
    }

    fn dropped(
        &mut self,
        position: KittyDropPosition,
        paths: &[PathBuf],
    ) -> (KittyDropStatus, Option<Vec<u8>>) {
        let Some(id) = self.client else {
            return (KittyDropStatus::Disabled, None);
        };
        if !matches!(&self.transfer, Transfer::Hover(hover) if hover.copy && hover.uri_list) {
            return (KittyDropStatus::Reject, self.left());
        }
        let Some(uris) = offer_uris(paths) else {
            return (KittyDropStatus::Reject, self.left());
        };
        self.transfer = Transfer::Dropped {
            uris,
            remaining: MAX_URI_BYTES,
        };
        (
            KittyDropStatus::Copy,
            Some(move_record(id, 'M', position, URI_LIST)),
        )
    }
}

impl TerminalSession {
    /// Offer a native copy-only file drag and return the pane's latest response.
    pub fn kitty_drag_moved(&self, position: KittyDropPosition) -> Result<KittyDropStatus> {
        let writer = self.writer.clone();
        self.worker.query(move |screen| {
            let (status, event) = screen.kitty_drop.moved(position);
            Self::write_kitty_drop_event(&writer, event)?;
            Ok(status)
        })
    }

    pub fn kitty_drag_left(&self) -> Result<()> {
        let writer = self.writer.clone();
        self.worker
            .query(move |screen| Self::write_kitty_drop_event(&writer, screen.kitty_drop.left()))
    }

    /// Commit only an actual native drop. File contents are never opened here.
    pub fn kitty_drop_files(
        &self,
        position: KittyDropPosition,
        paths: &[PathBuf],
    ) -> Result<KittyDropStatus> {
        let paths = paths.to_vec();
        let writer = self.writer.clone();
        self.worker.query(move |screen| {
            let (status, event) = screen.kitty_drop.dropped(position, &paths);
            Self::write_kitty_drop_event(&writer, event)?;
            Ok(status)
        })
    }

    fn write_kitty_drop_event(
        writer: &std::sync::mpsc::Sender<Vec<u8>>,
        event: Option<Vec<u8>>,
    ) -> Result<()> {
        if let Some(bytes) = event {
            writer
                .send(bytes)
                .map_err(|_| anyhow!("terminal input closed"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Screen, Size, control_strings::ControlStrings};

    const POINT: KittyDropPosition = KittyDropPosition {
        col: 2,
        row: 3,
        x: 19,
        y: 38,
    };

    fn request(state: &mut KittyDrop, metadata: &str, payload: &[u8]) -> Option<String> {
        state
            .command(DropRequest::parse(metadata.as_bytes(), payload).unwrap())
            .map(|response| String::from_utf8(response).unwrap())
    }

    fn path(label: &str) -> PathBuf {
        #[cfg(windows)]
        let root = PathBuf::from(r"C:\drop");
        #[cfg(not(windows))]
        let root = PathBuf::from("/tmp/drop");
        root.join(label)
    }

    #[test]
    fn osc72_waits_for_st_and_answers_once_before_device_attributes() {
        let mut screen = Screen::new(Size::new(80, 24).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        for byte in b"\x1b]72;t=q:i=42\x1b" {
            controls.advance(&mut screen, &[*byte]);
        }
        assert!(screen.take_replies().is_empty());
        controls.advance(&mut screen, b"\\\x1b[c");
        let replies = screen.take_replies();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0], b"\x1b]72;t=q:i=42;\x1b\\");
        assert!(replies[1].starts_with(b"\x1b[?"));

        controls.advance(&mut screen, b"\x1b]72;t=a\x1bX\x1b]72;t=a\x18");
        assert_eq!(
            screen.kitty_drop.moved(POINT),
            (KittyDropStatus::Disabled, None)
        );
    }

    #[test]
    fn a_user_drop_is_required_after_copy_and_mime_negotiation() {
        let mut state = KittyDrop::default();
        assert!(request(&mut state, "t=a:x=1", b"1:foreign-machine").is_none());
        assert_eq!(state.moved(POINT), (KittyDropStatus::Disabled, None));
        request(&mut state, "t=a:i=4", b"");
        let (status, first) = state.moved(POINT);
        assert_eq!(status, KittyDropStatus::Reject);
        assert_eq!(
            first.unwrap(),
            b"\x1b]72;t=m:x=2:y=3:X=19:Y=38:o=1:i=4;text/uri-list\x1b\\"
        );
        assert!(
            request(&mut state, "t=r:x=1", b"")
                .unwrap()
                .contains("t=R:x=1:i=4;EPERM")
        );
        request(&mut state, "t=m:o=2", b"text/uri-list");
        assert_eq!(state.moved(POINT), (KittyDropStatus::Reject, None));
        request(&mut state, "t=m:o=1", b"text/plain");
        assert_eq!(state.moved(POINT), (KittyDropStatus::Reject, None));
        request(&mut state, "t=m:o=1:i=5", b"text/uri-list");
        assert_eq!(state.moved(POINT), (KittyDropStatus::Reject, None));
        request(&mut state, "t=m:o=1:i=4", b"text/uri-list");
        assert_eq!(state.moved(POINT), (KittyDropStatus::Copy, None));
        let later = KittyDropPosition { x: 20, ..POINT };
        assert_eq!(
            state.moved(later).1.unwrap(),
            b"\x1b]72;t=m:x=2:y=3:X=20:Y=38:o=1:i=4;\x1b\\"
        );
        assert_eq!(state.left().unwrap(), b"\x1b]72;t=m:x=-1:y=-1:i=4;\x1b\\");
        assert_eq!(
            state.dropped(later, &[path("a")]),
            (KittyDropStatus::Reject, None)
        );
        assert!(
            request(&mut state, "t=r:x=1", b"")
                .unwrap()
                .contains(";EPERM")
        );
        request(&mut state, "t=A", b"");
        assert_eq!(state.moved(POINT), (KittyDropStatus::Disabled, None));
    }

    #[test]
    fn actual_drop_sends_chunked_encoded_uris_and_conclusion_releases_them() {
        let mut state = KittyDrop::default();
        request(&mut state, "t=a:i=4", b"text/uri-list");
        state.moved(POINT);
        request(&mut state, "t=m:o=1:m=1:i=4", b"text/uri-");
        assert_eq!(state.moved(POINT), (KittyDropStatus::Reject, None));
        assert!(
            request(&mut state, "t=q:i=7", b"")
                .unwrap()
                .contains("t=q:i=7")
        );
        request(&mut state, "m=0:i=4", b"list");
        let paths: Vec<_> = (0..300)
            .map(|index| path(&format!("{index} #日本.txt")))
            .collect();
        let (status, actual_drop) = state.dropped(POINT, &paths);
        assert_eq!(status, KittyDropStatus::Copy);
        assert_eq!(
            actual_drop.unwrap(),
            b"\x1b]72;t=M:x=2:y=3:X=19:Y=38:o=1:i=4;text/uri-list\x1b\\"
        );
        assert!(state.left().is_none());
        assert!(
            request(&mut state, "t=r:x=1:i=5", b"")
                .unwrap()
                .contains(";EPERM")
        );
        let response = request(&mut state, "t=r:x=1:i=4", b"").unwrap();
        let records: Vec<_> = response.split_terminator("\x1b\\").collect();
        let (terminator, records) = records.split_last().unwrap();
        assert_eq!(*terminator, "\x1b]72;t=r:x=1:y=0:X=0:Y=0:m=0:i=4;");
        assert!(records.len() > 1);
        let mut uris = Vec::new();
        for record in records {
            let payload = record
                .strip_prefix("\x1b]72;t=r:x=1:y=0:X=0:Y=0:m=1:i=4;")
                .unwrap();
            assert!(payload.len() <= MAX_PAYLOAD);
            uris.extend(STANDARD_NO_PAD.decode(payload).unwrap());
        }
        assert_eq!(uris, offer_uris(&paths).unwrap().into_bytes());
        assert!(
            String::from_utf8(uris)
                .unwrap()
                .contains("%20%23%E6%97%A5%E6%9C%AC.txt\r\n")
        );
        request(&mut state, "t=r:o=1:i=4", b"");
        assert!(
            request(&mut state, "t=r:x=1:i=4", b"")
                .unwrap()
                .contains(";EPERM")
        );
    }

    #[test]
    fn cancellation_and_remote_requests_do_not_send_queues_or_file_contents() {
        let mut screen = Screen::new(Size::new(80, 24).unwrap()).unwrap();
        let mut controls = ControlStrings::default();
        controls.advance(&mut screen, b"\x1b]72;t=a\x1b\\");
        let start = |screen: &mut Screen, controls: &mut ControlStrings| {
            screen.kitty_drop.moved(POINT);
            controls.advance(screen, b"\x1b]72;t=m:o=1\x1b\\");
            assert_eq!(
                screen.kitty_drop.dropped(POINT, &[path("consented")]).0,
                KittyDropStatus::Copy
            );
        };
        start(&mut screen, &mut controls);
        controls.advance(&mut screen, b"\x1b]72;t=r:x=1\x1b\\\x1b]72;t=r:o=0\x1b\\");
        assert!(screen.take_replies().is_empty());
        start(&mut screen, &mut controls);
        controls.advance(&mut screen, b"\x1b]72;t=r:x=1:y=1\x1b\\");
        assert_eq!(
            screen.take_replies(),
            [b"\x1b]72;t=R:x=1:y=1;EINVAL\x1b\\".to_vec()]
        );
        controls.advance(&mut screen, b"\x1b]72;t=r:x=1\x1b\\");
        assert_eq!(
            screen.take_replies(),
            [b"\x1b]72;t=R:x=1;EPERM\x1b\\".to_vec()]
        );
        start(&mut screen, &mut controls);
        controls.advance(&mut screen, b"\x1b]72;t=r:x=1\x1b\\\x1bc");
        assert!(screen.take_replies().is_empty());
        assert_eq!(screen.kitty_drop.moved(POINT).0, KittyDropStatus::Reject);
    }
}
