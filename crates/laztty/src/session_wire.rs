use crate::session_frame::WireFrame;
use laztty_core::{
    ColorOutput, CursorShape, DndEvent, KittyGraphicsOptions, Rgb, ShellEvent, TerminalSession,
};
pub use laztty_session::TabSummary;
use laztty_session::{Direction, SshHost};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

mod clipboard;
mod codec;
mod history;
mod input;
pub use history::HistoryAction;
#[cfg(test)]
mod tests;
mod view;
mod webview;
pub(crate) use webview::NativePageEvent;
mod window;
// Limit page requests across the whole attachment, including all mounts.
pub(crate) const ASSET_REQUESTS: usize = 32;
pub(crate) const PAGE_CALLS: usize = 16;
pub use webview::{PageAction, PagePush, PageRequest, Surface, WindowPush};
pub(crate) use window::{Lane, WindowReader, write_window};

#[cfg(test)]
pub use self::clipboard::CLIPBOARD_PART_BYTES;
pub use self::clipboard::{
    ClipboardPart, ClipboardParts, ClipboardReadPrompt, ClipboardWrite, LEGACY_CLIPBOARD_BYTES,
    clipboard_part,
};
use self::codec::{LIMIT, LimitedBody, read_body_with, read_length, write_body};
pub use self::codec::{WireCodec, read, read_with, write, write_with};
pub use self::input::{Command, Input, Physical};
#[cfg(test)]
pub use self::view::{read_view, write_view};
pub use self::view::{read_view_with, write_legacy_view, write_view_with};

pub const VERSION: u32 = 2;
/// The server accepts `Command::KittyDnd` and sends `WindowReply::dnd`.
pub const FEATURE_KITTY_DND: &str = "kitty-dnd";
/// The server accepts `Command::AdjustPane`.
pub const FEATURE_ADJUST_PANE: &str = "adjust-pane";
pub const FEATURE_HISTORY: &str = "history-actions-v1";
pub const FEATURE_LOCAL_PASTE: &str = "local-clipboard-paste-v1";
/// Local owners can address the attached session from another connection.
pub const FEATURE_LOCAL_SESSION: &str = "local-session";
/// The peer negotiates binary CBOR framing after the JSON hello handshake.
pub const FEATURE_BINARY_WIRE: &str = "binary-wire";
/// The window may request row differences with PollCells instead of Poll.
pub const FEATURE_CELL_DELTAS: &str = "cell-deltas-v1";
/// Local owners can list, recover and discard saved workspace generations.
pub const FEATURE_WORKSPACE_RECOVERY: &str = "workspace-recovery-v1";
/// Storage failed to open. Only new local sessions can continue without it.
pub const FEATURE_STORAGE_UNAVAILABLE: &str = "workspace-storage-unavailable-v1";
/// Local owners can request program resume and explicitly discard a pending candidate.
pub const FEATURE_PROGRAM_RESUME: &str = "program-resume-v1";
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

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<Surface>,
    pub revision: u64,
    pub layout_revision: u64,
    pub grid: (u16, u16),
    pub active: u64,
    pub tab: usize,
    pub tabs: usize,
    pub labels: Vec<TabSummary>,
    pub panes: Vec<PaneFrame>,
    /// Non-running placements carry no terminal cells, history, or modes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dormant: Vec<DormantPane>,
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

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ScrollAck {
    pub serial: u64,
    pub moved: bool,
}

/// The GUI also allocates display cells for waiting panes. Include these
/// in the same budget on both sides before committing any cached frames.
pub(crate) fn fits_cell_limit(panes: &[PaneFrame], dormant: &[DormantPane]) -> bool {
    panes
        .iter()
        .map(|pane| pane.frame.cell_count())
        .chain(
            dormant
                .iter()
                .map(|pane| usize::from(pane.rect[2]) * usize::from(pane.rect[3])),
        )
        .try_fold(0usize, usize::checked_add)
        .is_some_and(|cells| cells <= crate::session_frame::MAX_FRAME_CELLS)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DormantState {
    #[default]
    Waiting,
    Starting,
    Failed,
    SshPlaceholder,
    /// No candidate arguments or other launch details travel in a snapshot.
    ResumePending,
    /// Waiting for the shell needed to resume a job. The pane can still be cancelled.
    PreparingShell,
}

impl DormantState {
    fn is_waiting(&self) -> bool {
        *self == Self::Waiting
    }
}

#[derive(Serialize, Deserialize)]
pub struct DormantPane {
    pub id: u64,
    pub rect: [u16; 4],
    #[serde(default, skip_serializing_if = "DormantState::is_waiting")]
    pub state: DormantState,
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
