use crate::{config::Direction, session_frame::WireFrame};
use anyhow::{Result, ensure};
use laztty_core::{
    ColorOutput, CursorShape, Key, KeyAction, KeyModifiers, KittyGraphicsOptions, Modifiers,
    MouseEvent, MousePixels, PhysicalKey, PhysicalKeyEvent, Rgb, TerminalProgress,
};
use laztty_session::SshHost;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

mod view;
pub use view::{read_view, write_legacy_view, write_view};

pub const VERSION: u32 = 1;
pub const USER_VAR_QUEUE_CAPACITY: usize = 256;
pub const SESSION_CHANGED_MESSAGE: u32 = WM_APP + 8;
const LIMIT: usize = 64 << 20;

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

#[derive(Serialize, Deserialize)]
pub enum Request {
    Hello {
        version: u32,
        build: String,
        #[serde(default)]
        large_views: bool,
    },
    // Force attach-only access for a stdio bridge running in the owner's logon.
    BridgeHello {
        version: u32,
        build: String,
        #[serde(default)]
        large_views: bool,
    },
    List,
    Create {
        name: String,
        launch: Launch,
    },
    Attach {
        name: String,
    },
    WatchUserVars {
        names: BTreeSet<String>,
    },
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
    pub view: Reply,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<ClipboardWrite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct ClipboardWrite {
    pub epoch: u64,
    pub text: String,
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
    pub user_var_events: Vec<UserVarEvent>,
}

#[derive(Serialize, Deserialize)]
pub struct UserVarEvent {
    pub pane_id: u64,
    pub name: String,
    pub value: String,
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
    let size = read_length(reader)?;
    read_body(reader, size)
}

fn read_length(reader: &mut impl Read) -> io::Result<usize> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    Ok(u32::from_le_bytes(header) as usize)
}

fn read_body<T: DeserializeOwned>(reader: &mut impl Read, size: usize) -> Result<T> {
    ensure!(
        (1..=LIMIT).contains(&size),
        "invalid session message length"
    );
    let mut body = vec![0; size];
    reader.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

pub fn write<T: Serialize>(writer: &mut impl Write, message: &T) -> Result<()> {
    let mut body = LimitedBody::default();
    serde_json::to_writer(&mut body, message)?;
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
                ..
            }
        ));
        assert!(matches!(
            bridge,
            Request::BridgeHello {
                large_views: false,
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
        let Command::Input {
            follow_selection, ..
        } = serde_json::from_str::<Command>(r#"{"Input":{"pane":7,"input":{"Text":"q"}}}"#)
            .unwrap()
        else {
            panic!("expected input");
        };
        assert!(!follow_selection);

        // A peer without the field keeps the explicit pane.
        #[derive(Deserialize)]
        enum Previous {
            Input { pane: u64 },
        }
        let followed = serde_json::to_string(&input(true)).unwrap();
        let Previous::Input { pane } = serde_json::from_str::<Previous>(&followed).unwrap();
        assert_eq!(pane, 7);
    }
}
