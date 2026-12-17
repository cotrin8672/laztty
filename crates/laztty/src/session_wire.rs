use laztty_core::{
    ColorOutput, CursorShape, DndEvent, KittyGraphicsOptions, Rgb, ShellEvent, TerminalSession,
};
pub use laztty_session::TabSummary;
use laztty_session::{Direction, SshHost};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

mod history;
mod input;
pub use history::HistoryAction;
#[cfg(test)]
mod tests;
mod webview;
pub(crate) use webview::NativePageEvent;
mod window;
// Limit page requests across the whole attachment, including all mounts.
pub(crate) const ASSET_REQUESTS: usize = 32;
pub(crate) const PAGE_CALLS: usize = 16;
pub use self::input::{Command, Input, Physical};
#[cfg(test)]
pub use laztty_wire::{CLIPBOARD_PART_BYTES, LIMIT, read_view, write_view};
pub use laztty_wire::{
    ClipboardPart, ClipboardParts, ClipboardReadPrompt, ClipboardWrite, DormantPane, DormantState,
    FEATURE_ADJUST_PANE, FEATURE_BINARY_WIRE, FEATURE_CELL_DELTAS, FEATURE_HISTORY,
    FEATURE_KITTY_DND, FEATURE_LOCAL_PASTE, FEATURE_LOCAL_SESSION, FEATURE_PROGRAM_RESUME,
    FEATURE_STORAGE_UNAVAILABLE, FEATURE_WORKSPACE_RECOVERY, LEGACY_CLIPBOARD_BYTES, Lane,
    PaneFrame, ScrollAck, VERSION, WireCodec, clipboard_part, fits_cell_limit, read,
    read_view_with, read_with, write, write_view_with, write_window, write_with,
};
pub use webview::{PageAction, PagePush, PageRequest, Surface, WindowPush};
pub(crate) use window::WindowReader;

pub fn write_legacy_view<T: Serialize>(
    writer: &mut impl std::io::Write,
    message: T,
    view: fn(&mut T) -> &mut Reply,
) -> anyhow::Result<()> {
    laztty_wire::write_legacy_view(writer, message, |message| match view(message) {
        Reply::Snapshot(snapshot) => &mut snapshot.panes,
        _ => &mut [],
    })
}

pub const SHELL_EVENT_QUEUE_CAPACITY: usize = 256;
pub const SESSION_CHANGED_MESSAGE: u32 = WM_APP + 8;

#[derive(Serialize, Deserialize)]
pub struct Launch {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub program_resume: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_rules: Vec<ProgramRule>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramRule {
    pub image: String,
    pub cwd_under: String,
    pub args: Vec<ProgramArgument>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramArgument {
    Literal(String),
    Uuid,
}

#[derive(Serialize, Deserialize)]
pub struct Reload {
    pub default_command: Vec<String>,
    pub style: LaunchStyle,
    pub palette_changed: bool,
    pub color: ColorOutput,
    pub kitty_graphics: KittyGraphicsOptions,
    pub filter: ShellEventFilter,
}

impl Reload {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.default_command
                .first()
                .is_some_and(|exe| !exe.is_empty())
                && self.default_command.iter().all(|arg| !arg.contains('\0')),
            "invalid default command"
        );
        self.filter.validate()
    }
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

/// Identify the exact generation shown to the caller, even if a name is reused.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryTarget {
    pub name: String,
    pub id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub target: RecoveryTarget,
    pub saved_at_unix_ms: u64,
    pub reason: String,
}

/// Never interpolate shell syntax into a suggested command.
pub(crate) fn command_name(name: &str) -> &str {
    if !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "._-".contains(c))
    {
        name
    } else {
        "NAME"
    }
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    /// First message on a dedicated local hook connection, never a view request.
    ShellJob {
        id: String,
        path: Option<String>,
    },
    Hello {
        version: u32,
        build: String,
        #[serde(default)]
        large_views: bool,
        #[serde(default)]
        binary_wire: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        workspace_recovery: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        program_resume: bool,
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
    ListRecoverable,
    Recover {
        target: RecoveryTarget,
        launch: Launch,
    },
    Discard {
        target: RecoveryTarget,
    },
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
    /// Window clients process each received view before acknowledging it here.
    /// Resync still acknowledges image-cache receipt, but requests full cells.
    PollCells {
        after: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        resync: bool,
    },
    Scroll {
        after: Option<u64>,
        layout: u64,
        scroll: WheelScroll,
    },
    /// Switch an attached connection to independent window input and view responses.
    StartWindow,
    EnableWebviews,
    Webview(PageRequest),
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
    CreateAuto {
        launch: Launch,
    },
    AttachedSession,
    LinkAt(LinkPoint),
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
    Recoverable(Vec<RecoveryEntry>),
    Controlled(ControlReply),
    CopiedOutput(String),
    Ok,
    Snapshot(Snapshot),
    Unchanged,
    Ended,
    Error(String),
    AttachedSession {
        name: String,
        id: String,
        ssh_share: bool,
    },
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgramAction {
    Resume,
    Shell,
    Cancel,
}

/// Sent only to the requesting local window, never in a shared snapshot.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramPrompt {
    pub id: u64,
    pub pane: u64,
    pub layout: u64,
    pub image: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub source: String,
    pub reason: Option<String>,
    pub job: bool,
}

impl std::fmt::Debug for ProgramPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgramPrompt").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPoint {
    pub pane: u64,
    pub col: u16,
    pub row: i32,
    pub offset: u32,
    pub revision: u64,
    pub preceding: bool,
}

#[derive(Serialize, Deserialize)]
pub struct LinkResult {
    pub point: LinkPoint,
    pub link: Option<(String, std::ops::RangeInclusive<usize>)>,
}

#[derive(Serialize, Deserialize)]
pub struct WindowReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkResult>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_prompt: Option<ProgramPrompt>,
}

#[derive(Serialize, Deserialize)]
pub struct PaneDnd {
    pub pane: u64,
    pub event: DndEvent,
}

pub type Snapshot = laztty_wire::Snapshot<Surface, TabSummary, PaneEvent>;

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
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.user_vars
                .iter()
                .all(|name| laztty_core::UserVars::valid_name(name)),
            "invalid user variable name"
        );
        Ok(())
    }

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
