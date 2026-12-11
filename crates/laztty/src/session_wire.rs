use crate::{config::Direction, session_frame::WireFrame};
use anyhow::{Result, ensure};
use laztty_core::{
    ColorOutput, CursorShape, Key, KeyAction, KeyModifiers, KittyGraphicsOptions, Modifiers,
    MouseEvent, MousePixels, PhysicalKey, PhysicalKeyEvent, Rgb, ShellEvent, TerminalProgress,
    TerminalSession,
};
use laztty_core::{DndEvent, DndInput};
use laztty_session::SshHost;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
    path::PathBuf,
};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

mod view;
#[cfg(test)]
pub use view::{read_view, write_view};
pub use view::{read_view_with, write_legacy_view, write_view_with};

pub const VERSION: u32 = 1;
/// The server accepts `Command::KittyDnd` and sends `WindowReply::dnd`.
pub const FEATURE_KITTY_DND: &str = "kitty-dnd";
/// The server accepts `Command::AdjustPane`.
pub const FEATURE_ADJUST_PANE: &str = "adjust-pane";
/// The peer negotiates binary CBOR framing after the JSON hello handshake.
pub const FEATURE_BINARY_WIRE: &str = "binary-wire";
pub const SHELL_EVENT_QUEUE_CAPACITY: usize = 256;
pub const SESSION_CHANGED_MESSAGE: u32 = WM_APP + 8;
const LIMIT: usize = 64 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WireCodec {
    #[default]
    Json,
    Binary,
}

#[derive(Serialize, Deserialize)]
pub struct Launch {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<SshHost>,
    pub default_command: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    pub grid: (u16, u16),
    pub cell_px: (u32, u32),
    pub color: ColorOutput,
    #[serde(default)]
    pub kitty_graphics: KittyGraphicsOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<LaunchStyle>,
}

#[derive(Serialize, Deserialize)]
pub struct LaunchStyle {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
    pub cursor: CursorShape,
    pub cursor_blinking: bool,
    pub cursor_foreground: Option<Rgb>,
    pub cursor_background: Option<Rgb>,
    pub cursor_border: Option<Rgb>,
}

impl LaunchStyle {
    pub(crate) fn apply(&self, terminal: &TerminalSession) {
        self.apply_palette(terminal);
        self.apply_cursor(terminal);
    }

    pub(crate) fn apply_palette(&self, terminal: &TerminalSession) {
        terminal.set_default_colors(self.foreground, self.background);
        terminal.set_ansi_palette(self.ansi);
    }

    pub(crate) fn apply_cursor(&self, terminal: &TerminalSession) {
        terminal.set_default_cursor(self.cursor, self.cursor_blinking);
        terminal.set_cursor_colors(
            self.cursor_foreground,
            self.cursor_background,
            self.cursor_border,
        );
    }
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Hello {
        version: u32,
        build: String,
        #[serde(default)]
        large_views: bool,
        #[serde(default)]
        binary_wire: bool,
    },
    // Force attach-only access for a stdio bridge running in the owner's logon.
    BridgeHello {
        version: u32,
        build: String,
        #[serde(default)]
        large_views: bool,
        #[serde(default)]
        binary_wire: bool,
    },
    List,
    Create {
        name: String,
        launch: Launch,
    },
    Attach {
        name: String,
    },
    WatchShellEvents(ShellEventFilter),
    WatchView {
        hwnd: u64,
    },
    Close {
        name: String,
    },
    Poll {
        after: Option<u64>,
    },
    Scroll {
        after: Option<u64>,
        layout: u64,
        scroll: WheelScroll,
    },
    /// Switch an attached connection to independent window input and view responses.
    StartWindow,
    WindowFocus {
        focused: bool,
        epoch: u64,
        /// The window accepts `ClipboardWrite::part` and `WindowReply::clipboard_read`.
        /// A v1 window omits it and keeps the single-message 1 MiB write limit.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clipboard_transfer: bool,
    },
    /// The window's decision about `WindowReply::clipboard_read`. Only sent to
    /// a server that offered a read. `None` denies; text may arrive in parts.
    ClipboardReply {
        id: u64,
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        part: Option<ClipboardPart>,
    },
    Command {
        layout: Option<u64>,
        command: Command,
    },
    PaneCommand {
        pane_id: u64,
        command: Command,
    },
    Control {
        name: String,
        session_id: Option<String>,
        operation: Control,
    },
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Hello {
        version: u32,
        server_pid: u32,
        build: String,
        instance: String,
        /// Optional protocol features. Version 1 peers omit and ignore it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    Sessions(Vec<String>),
    Controlled(ControlReply),
    CopiedOutput(String),
    Ok,
    Snapshot(Snapshot),
    Unchanged,
    Ended,
    Error(String),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Control {
    Panes {},
    Split {
        pane_id: u64,
        direction: Direction,
        cwd: Option<String>,
        #[serde(default)]
        argv: Vec<String>,
    },
    NewTab {
        cwd: Option<String>,
        #[serde(default)]
        argv: Vec<String>,
    },
    Focus {
        pane_id: u64,
        direction: Direction,
    },
    Resize {
        pane_id: u64,
        direction: Direction,
        cells: i32,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum ControlReply {
    Panes { panes: Vec<PaneInfo> },
    Created { tab_id: u64, pane_id: u64 },
    Focused { moved: bool },
    Resized { resized: bool },
}

#[derive(Serialize, Deserialize)]
pub struct PaneInfo {
    pub tab_id: u64,
    pub pane_id: u64,
    pub cwd: String,
    pub program: String,
    /// Column, row, width and height in the common terminal grid.
    pub rect: [u16; 4],
}

#[derive(Serialize, Deserialize)]
pub struct WindowReply {
    /// OSC 72 events for drops and drags this window owns, in pane order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dnd: Vec<PaneDnd>,
    pub view: Reply,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<ClipboardWrite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_read: Option<ClipboardReadPrompt>,
}

#[derive(Serialize, Deserialize)]
pub struct PaneDnd {
    pub pane: u64,
    pub event: DndEvent,
}

#[derive(Serialize, Deserialize)]
pub struct ClipboardWrite {
    pub epoch: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<ClipboardPart>,
}

/// An OSC 52 query from a pane, offered to the focused window that shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardReadPrompt {
    pub id: u64,
    pub pane: u64,
}

/// One UTF-8 slice of a clipboard text larger than one message carries.
/// `offset` and `total` count bytes; `serial` names the whole text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardPart {
    pub serial: u64,
    pub offset: u64,
    pub total: u64,
}

/// Clipboard text in one message stays far below `LIMIT` even when JSON
/// escapes every byte and the same reply carries a full frame.
pub const CLIPBOARD_PART_BYTES: usize = 1 << 20;
/// A v1 window receives a write only when it fits in one message, as before.
pub const LEGACY_CLIPBOARD_BYTES: usize = 1 << 20;

/// The slice of `text` that starts at `offset`. Text that fits in one part is
/// sent whole without a part header, as v1 did.
pub fn clipboard_part(serial: u64, text: &str, offset: usize) -> (Option<ClipboardPart>, &str) {
    if offset == 0 && text.len() <= CLIPBOARD_PART_BYTES {
        return (None, text);
    }
    let end = text.floor_char_boundary(offset.saturating_add(CLIPBOARD_PART_BYTES));
    let part = ClipboardPart {
        serial,
        offset: offset as u64,
        total: text.len() as u64,
    };
    (Some(part), &text[offset..end])
}

/// Reassembles parts in order. A part that does not continue the current text
/// discards it, so only a whole text is ever returned.
#[derive(Default)]
pub struct ClipboardParts(Option<(ClipboardPart, String)>);

impl ClipboardParts {
    pub fn accept(&mut self, part: Option<ClipboardPart>, text: String) -> Option<String> {
        let Some(part) = part else {
            self.0 = None;
            return Some(text);
        };
        if part.offset == 0 {
            self.0 = Some((part, String::new()));
        }
        let (first, mut whole) = self.0.take()?;
        let end = part.offset.checked_add(text.len() as u64)?;
        if (first.serial, first.total) != (part.serial, part.total)
            || whole.len() as u64 != part.offset
            || end > part.total
            || text.is_empty()
        {
            return None;
        }
        whole.push_str(&text);
        if end == part.total {
            return Some(whole);
        }
        self.0 = Some((first, whole));
        None
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// An incomplete text is waiting for its next part.
    pub fn waiting(&self) -> bool {
        self.0.is_some()
    }
}

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    pub revision: u64,
    pub layout_revision: u64,
    pub grid: (u16, u16),
    pub active: u64,
    pub tab: usize,
    pub tabs: usize,
    pub labels: Vec<TabSummary>,
    pub panes: Vec<PaneFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_ack: Option<ScrollAck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shell_events: Vec<PaneEvent>,
}

#[derive(Serialize, Deserialize)]
pub struct PaneEvent {
    pub pane_id: u64,
    #[serde(flatten)]
    pub event: ShellEvent,
}

#[derive(Default, Serialize, Deserialize)]
pub struct ShellEventFilter {
    #[serde(default)]
    pub user_vars: BTreeSet<String>,
    #[serde(default)]
    pub command_finished: bool,
}

impl ShellEventFilter {
    pub fn is_empty(&self) -> bool {
        self.user_vars.is_empty() && !self.command_finished
    }

    pub fn accepts(&self, event: &ShellEvent) -> bool {
        match event {
            ShellEvent::UserVarSet { name, .. } => self.user_vars.contains(name),
            ShellEvent::CommandFinished { .. } => self.command_finished,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct WheelScroll {
    pub pane: u64,
    pub rows: f64,
    pub shift: bool,
    pub serial: Option<u64>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ScrollAck {
    pub serial: u64,
    pub moved: bool,
}
#[derive(Serialize, Deserialize)]
pub struct TabSummary {
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TerminalProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct PaneFrame {
    pub id: u64,
    /// Column, row, width and height in the common terminal grid.
    pub rect: [u16; 4],
    pub frame: WireFrame,
    #[serde(default)]
    pub history_rows: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_revision: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub enum Command {
    Resize {
        grid: (u16, u16),
        cell_px: (u32, u32),
    },
    Input {
        pane: u64,
        input: Input,
        /// Deliver to the view's current selection. The sender sets this while
        /// its own selection change has not reached a presented scene yet.
        /// `pane` remains the presented target for peers without this field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        follow_selection: bool,
    },
    FocusPane(u64),
    FocusDirection(Direction),
    FocusTab(usize),
    RelativeTab(i32),
    NewTab,
    OpenSsh(SshHost),
    Split(Direction),
    Open {
        split: Option<Direction>,
        argv: Vec<String>,
        cwd: Option<String>,
    },
    Adjust {
        direction: Direction,
        cells: i32,
    },
    /// Move the divider beside `pane` by `cells` toward `direction`. Sent only
    /// to servers with `FEATURE_ADJUST_PANE`.
    AdjustPane {
        pane: u64,
        direction: Direction,
        cells: i32,
    },
    ClosePane(u64),
    CloseTab {
        pane: u64,
    },
    TakeSize,
    CopyOutput {
        pane: u64,
        col: u16,
        row: i32,
        scroll_offset: u32,
        screen_revision: u64,
    },
    /// A native drag and drop request. Sent only to servers with `FEATURE_KITTY_DND`.
    KittyDnd {
        pane: u64,
        input: DndInput,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fallback_paths: Vec<PathBuf>,
    },
}

impl Command {
    pub fn needs_layout(&self) -> bool {
        matches!(
            self,
            Self::Input {
                input: Input::Mouse { .. },
                ..
            } | Self::CopyOutput { .. }
                | Self::NewTab
                | Self::OpenSsh(_)
                | Self::Split(_)
                | Self::Open { .. }
                | Self::Adjust { .. }
                | Self::AdjustPane { .. }
                | Self::FocusTab(_)
                | Self::RelativeTab(_)
                | Self::FocusDirection(_)
                | Self::CloseTab { .. }
                | Self::ClosePane(_)
        )
    }

    /// Whether the command can move the sending view to another pane.
    pub fn changes_selection(&self) -> bool {
        matches!(
            self,
            Self::FocusPane(_)
                | Self::FocusDirection(_)
                | Self::FocusTab(_)
                | Self::RelativeTab(_)
                | Self::NewTab
                | Self::OpenSsh(_)
                | Self::Split(_)
                | Self::Open { .. }
                | Self::ClosePane(_)
                | Self::CloseTab { .. }
        )
    }
}

#[derive(Serialize, Deserialize)]
pub enum Input {
    Text(String),
    CommitCharacters(String),
    ImeCommit(String),
    Paste(String),
    Key(Key, Modifiers),
    Physical {
        event: Physical,
        legacy: Option<Key>,
        mods: Modifiers,
    },
    Mouse {
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: MousePixels,
    },
    Focus(bool),
    Scroll(i32),
    ScrollByPrompt(i16),
}

#[derive(Serialize, Deserialize)]
pub struct Physical {
    pub key: u32,
    pub action: KeyAction,
    pub modifiers: KeyModifiers,
    pub consumed_modifiers: KeyModifiers,
    pub unshifted: Option<char>,
    pub text: Option<String>,
    pub composing: bool,
    /// Preserve the raw interrupt fallback when Kitty keyboard mode is off,
    /// including for Windows applications using Win32 input mode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_interrupt: bool,
}
impl Physical {
    pub fn event(&self) -> PhysicalKeyEvent<'_> {
        PhysicalKeyEvent {
            key: PhysicalKey::from_code(self.key),
            action: self.action,
            modifiers: self.modifiers,
            consumed_modifiers: self.consumed_modifiers,
            unshifted: self.unshifted,
            text: self.text.as_deref(),
            composing: self.composing,
        }
    }
}

impl From<PhysicalKeyEvent<'_>> for Physical {
    fn from(event: PhysicalKeyEvent<'_>) -> Self {
        Self {
            key: event.key.code(),
            action: event.action,
            modifiers: event.modifiers,
            consumed_modifiers: event.consumed_modifiers,
            unshifted: event.unshifted,
            text: event.text.map(str::to_owned),
            composing: event.composing,
            legacy_interrupt: false,
        }
    }
}

pub fn read<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T> {
    read_with(reader, WireCodec::Json)
}

pub fn read_with<T: DeserializeOwned>(reader: &mut impl Read, codec: WireCodec) -> Result<T> {
    let size = read_length(reader)?;
    read_body_with(reader, size, codec)
}

fn read_length(reader: &mut impl Read) -> io::Result<usize> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    Ok(u32::from_le_bytes(header) as usize)
}

fn read_body_with<T: DeserializeOwned>(
    reader: &mut impl Read,
    size: usize,
    codec: WireCodec,
) -> Result<T> {
    ensure!(
        (1..=LIMIT).contains(&size),
        "invalid session message length"
    );
    let mut body = vec![0; size];
    reader.read_exact(&mut body)?;
    decode_slice(&body, codec)
}

fn decode_slice<T: DeserializeOwned>(body: &[u8], codec: WireCodec) -> Result<T> {
    match codec {
        WireCodec::Json => Ok(serde_json::from_slice(body)?),
        WireCodec::Binary => {
            let mut cursor = body;
            let value = ciborium::from_reader(&mut cursor)?;
            ensure!(
                cursor.is_empty(),
                "trailing bytes in binary session message"
            );
            Ok(value)
        }
    }
}

pub fn write<T: Serialize>(writer: &mut impl Write, message: &T) -> Result<()> {
    write_with(writer, message, WireCodec::Json)
}

pub fn write_with<T: Serialize>(
    writer: &mut impl Write,
    message: &T,
    codec: WireCodec,
) -> Result<()> {
    let mut body = LimitedBody::default();
    match codec {
        WireCodec::Json => serde_json::to_writer(&mut body, message)?,
        WireCodec::Binary => ciborium::into_writer(message, &mut body)?,
    }
    write_body(writer, &body.bytes)
}

fn write_body(writer: &mut impl Write, body: &[u8]) -> Result<()> {
    writer.write_all(&(body.len() as u32).to_le_bytes())?;
    writer.write_all(body)?;
    writer.flush()?;
    Ok(())
}

#[derive(Default)]
struct LimitedBody {
    bytes: Vec<u8>,
    exceeded_limit: bool,
}

impl Write for LimitedBody {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > LIMIT - self.bytes.len() {
            self.exceeded_limit = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session message exceeds size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_v1_handshakes_do_not_enable_large_views() {
        let local =
            serde_json::from_str::<Request>(r#"{"Hello":{"version":1,"build":"abc"}}"#).unwrap();
        let bridge =
            serde_json::from_str::<Request>(r#"{"BridgeHello":{"version":1,"build":"abc"}}"#)
                .unwrap();
        assert!(matches!(
            local,
            Request::Hello {
                large_views: false,
                binary_wire: false,
                ..
            }
        ));
        assert!(matches!(
            bridge,
            Request::BridgeHello {
                large_views: false,
                binary_wire: false,
                ..
            }
        ));
    }
    #[test]
    fn physical_input_keeps_v1_wire_key_numbers() {
        let modifiers = concat!(
            r#"{"shift":false,"alt":false,"ctrl":false,"super_key":false,"caps_lock":false,"num_lock":false,"#,
            r#""right_shift":false,"right_alt":false,"right_ctrl":false,"right_super":false}"#,
        );
        for (key, code) in [
            (PhysicalKey::UNIDENTIFIED, 0),
            (PhysicalKey::A, 20),
            (PhysicalKey::PASTE, 175),
            (PhysicalKey::from_code(u32::MAX), u32::MAX),
        ] {
            let body = format!(
                concat!(
                    r#"{{"Physical":{{"event":{{"key":{},"action":"Repeat","modifiers":{},"consumed_modifiers":{},"#,
                    r#""unshifted":"a","text":"a","composing":false}},"legacy":null,"mods":{{"shift":false,"alt":false,"ctrl":false}}}}}}"#,
                ),
                code, modifiers, modifiers,
            );
            let mut v1 = (body.len() as u32).to_le_bytes().to_vec();
            v1.extend(body.bytes());

            let Input::Physical {
                event,
                legacy,
                mods,
            } = read(&mut v1.as_slice()).unwrap()
            else {
                panic!("expected physical input");
            };
            assert_eq!(event.event().key, key);

            let mut encoded = Vec::new();
            write(
                &mut encoded,
                &Input::Physical {
                    event: Physical::from(event.event()),
                    legacy,
                    mods,
                },
            )
            .unwrap();
            assert_eq!(encoded, v1, "v1 key code {code}");
        }
    }

    #[test]
    fn clipboard_extensions_are_optional_for_v1_peers() {
        let v1_focus = r#"{"WindowFocus":{"focused":true,"epoch":2}}"#;
        let focus: Request = serde_json::from_str(v1_focus).unwrap();
        assert!(matches!(
            focus,
            Request::WindowFocus {
                clipboard_transfer: false,
                ..
            }
        ));
        let without = Request::WindowFocus {
            focused: true,
            epoch: 2,
            clipboard_transfer: false,
        };
        assert_eq!(serde_json::to_string(&without).unwrap(), v1_focus);
        let reply: WindowReply =
            serde_json::from_str(r#"{"view":"Unchanged","clipboard":{"epoch":1,"text":"a"}}"#)
                .unwrap();
        assert!(reply.clipboard.unwrap().part.is_none() && reply.clipboard_read.is_none());
        let small = ClipboardWrite {
            epoch: 1,
            text: "a".into(),
            part: None,
        };
        assert_eq!(
            serde_json::to_string(&small).unwrap(),
            r#"{"epoch":1,"text":"a"}"#
        );
    }

    #[test]
    fn clipboard_parts_split_on_characters_and_reject_gaps() {
        let text = format!("{}日本", "x".repeat(CLIPBOARD_PART_BYTES - 1));
        let (first, head) = clipboard_part(4, &text, 0);
        assert_eq!(head.len(), CLIPBOARD_PART_BYTES - 1, "no split inside 日");
        let (second, tail) = clipboard_part(4, &text, head.len());
        assert_eq!(tail, "日本");
        // Escaped JSON for a full part of control characters fits in one message.
        let controls = "\u{1}".repeat(CLIPBOARD_PART_BYTES * 2);
        let (part, slice) = clipboard_part(5, &controls, 0);
        let mut message = Vec::new();
        write(
            &mut message,
            &ClipboardWrite {
                epoch: 1,
                text: slice.into(),
                part,
            },
        )
        .unwrap();

        let mut parts = ClipboardParts::default();
        assert_eq!(parts.accept(first, head.into()), None);
        assert!(parts.waiting());
        assert_eq!(parts.accept(second, tail.into()), Some(text.clone()));
        assert!(!parts.waiting());
        // Out of order, repeated or overlong parts discard the incomplete text.
        for (index, bad) in [
            second,
            Some(ClipboardPart {
                serial: 5,
                ..second.unwrap()
            }),
            Some(ClipboardPart {
                total: 1,
                ..second.unwrap()
            }),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(parts.accept(first, head.into()), None);
            let text = if index == 0 { head } else { tail };
            assert_eq!(parts.accept(bad, text.into()), None, "{index}");
            assert!(!parts.waiting(), "{index}");
            assert_eq!(parts.accept(second, tail.into()), None, "{index}");
        }
        assert_eq!(parts.accept(None, "whole".into()), Some("whole".into()));
    }

    #[test]
    fn reads_messages_individually_and_rejects_invalid_lengths() {
        let mut data = Vec::new();
        write(&mut data, &Request::List).unwrap();
        write(&mut data, &Request::Attach { name: "β".into() }).unwrap();
        let mut remaining = data.as_slice();
        assert!(matches!(read(&mut remaining).unwrap(), Request::List));
        assert!(matches!(read(&mut remaining).unwrap(),Request::Attach{name} if name=="β"));
        assert!(remaining.is_empty());
        for size in [0, LIMIT as u32 + 1, u32::MAX] {
            assert!(read::<Request>(&mut size.to_le_bytes().as_slice()).is_err());
        }
        assert!(read::<Request>(&mut &data[..6]).is_err());
    }

    #[test]
    fn follow_selection_is_an_optional_input_field() {
        let input = |follow_selection| Command::Input {
            pane: 7,
            input: Input::Text("q".into()),
            follow_selection,
        };
        let explicit = serde_json::to_string(&input(false)).unwrap();
        assert!(!explicit.contains("follow_selection"));
        assert!(matches!(
            serde_json::from_str::<Command>(r#"{"Input":{"pane":7,"input":{"Text":"q"}}}"#)
                .unwrap(),
            Command::Input {
                follow_selection: false,
                ..
            }
        ));
        // A peer without the field keeps the explicit pane.
        #[derive(Deserialize)]
        enum Previous {
            Input { pane: u64 },
        }
        let followed = serde_json::to_string(&input(true)).unwrap();
        let Previous::Input { pane } = serde_json::from_str::<Previous>(&followed).unwrap();
        assert_eq!(pane, 7);
    }

    #[test]
    fn binary_wire_roundtrip_avoids_base64_and_rejects_corrupt_cbor() {
        use laztty_core::{DndBytes, DndKey, ShellEvent};

        let raw_payload = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF, 0x42, 0x13];
        let request = Request::Command {
            layout: Some(9),
            command: Command::KittyDnd {
                pane: 3,
                input: DndInput::ReadData {
                    generation: 11,
                    key: DndKey {
                        x: 1,
                        y: 2,
                        handle: 3,
                    },
                    kind: 0,
                    link: None,
                    data: DndBytes(raw_payload.clone()),
                    end: true,
                },
                fallback_paths: vec![PathBuf::from("file.txt")],
            },
        };
        let mut json_wire = Vec::new();
        write_with(&mut json_wire, &request, WireCodec::Json).unwrap();
        let mut bin_wire = Vec::new();
        write_with(&mut bin_wire, &request, WireCodec::Binary).unwrap();
        assert!(bin_wire.len() < json_wire.len());

        let decoded: Request = read_with(&mut bin_wire.as_slice(), WireCodec::Binary).unwrap();
        match decoded {
            Request::Command {
                layout: Some(9),
                command:
                    Command::KittyDnd {
                        pane: 3,
                        input:
                            DndInput::ReadData {
                                generation: 11,
                                data,
                                end: true,
                                ..
                            },
                        ..
                    },
            } => assert_eq!(data.0, raw_payload),
            _ => panic!("unexpected decoded binary request"),
        }

        // Flattened ShellEvent inside PaneEvent roundtrips cleanly over CBOR.
        let reply = Reply::Snapshot(Snapshot {
            revision: 4,
            layout_revision: 2,
            grid: (80, 24),
            active: 1,
            tab: 0,
            tabs: 1,
            labels: vec![TabSummary {
                directory: "C:\\work".into(),
                program: "pwsh".into(),
                program_status: Some("ok".into()),
                progress: Some(TerminalProgress {
                    state: laztty_core::ProgressState::Normal,
                    percent: Some(50),
                }),
                ssh_host: Some("dev".into()),
            }],
            panes: Vec::new(),
            scroll_ack: Some(ScrollAck {
                serial: 7,
                moved: true,
            }),
            shell_events: vec![PaneEvent {
                pane_id: 1,
                event: ShellEvent::CommandFinished { exit_code: 0 },
            }],
        });
        let mut reply_bin = Vec::new();
        write_with(&mut reply_bin, &reply, WireCodec::Binary).unwrap();
        let Reply::Snapshot(decoded_snapshot) =
            read_with(&mut reply_bin.as_slice(), WireCodec::Binary).unwrap()
        else {
            panic!("expected decoded snapshot");
        };
        assert_eq!(decoded_snapshot.revision, 4);
        assert_eq!(decoded_snapshot.shell_events.len(), 1);
        assert!(matches!(
            decoded_snapshot.shell_events[0].event,
            ShellEvent::CommandFinished { exit_code: 0 }
        ));

        // Truncated CBOR or trailing garbage within the length frame must fail cleanly.
        assert!(
            read_with::<Request>(&mut &bin_wire[..bin_wire.len() - 1], WireCodec::Binary).is_err()
        );
        let body_len = u32::from_le_bytes(bin_wire[..4].try_into().unwrap()) + 1;
        let mut trailing = body_len.to_le_bytes().to_vec();
        trailing.extend_from_slice(&bin_wire[4..]);
        trailing.push(0x00);
        assert!(read_with::<Request>(&mut trailing.as_slice(), WireCodec::Binary).is_err());
    }
}
