pub use laztty_session::TabSummary;
use laztty_session::{Direction, SshHost};
use laztty_terminal_api::{
    ColorOutput, CursorShape, DndEvent, KittyGraphicsOptions, Rgb, ShellEvent,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

mod history;
mod input;
pub use history::HistoryAction;
#[cfg(test)]
mod tests;
mod view_control;
mod webview;
mod window;
#[cfg(feature = "server")]
pub(crate) use view_control::ViewInfo;
pub(crate) use view_control::unix_ms;
pub use view_control::{ViewAction, ViewInvocation, ViewList};
// Limit page requests across the whole attachment, including all mounts.
pub(crate) const ASSET_REQUESTS: usize = 32;
pub use self::input::{Command, Input, Physical};
#[cfg(test)]
pub use laztty_wire::{CLIPBOARD_PART_BYTES, LIMIT};
pub use laztty_wire::{
    ClipboardPart, ClipboardParts, ClipboardReadPrompt, ClipboardWrite, DormantState, ScrollAck,
    VERSION, WireCodec, clipboard_part, fits_cell_limit, read, read_with, write, write_with,
};
#[cfg(feature = "server")]
pub use laztty_wire::{DormantPane, Lane, PaneFrame, write_window};
pub use webview::{MountSpec, PageAction, PagePush, PageRequest, Surface, WindowPush};
#[cfg(feature = "client")]
pub(crate) use window::WindowReader;

/// The JSON hello is the last frame understood across incompatible sessions.
pub(crate) fn check_protocol(version: u32, build: &str, expected: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        version == VERSION,
        "incompatible session protocol version {version} (expected {VERSION})"
    );
    anyhow::ensure!(
        !build.is_empty() && build == expected,
        "incompatible session build (client and server must use the same build)"
    );
    Ok(())
}

pub const SHELL_EVENT_QUEUE_CAPACITY: usize = 256;
pub const SESSION_CHANGED_MESSAGE: u32 = WM_APP + 8;

#[derive(Serialize, Deserialize)]
pub struct Launch {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub program_resume: bool,
    /// Resume verified candidates after a clean shutdown without asking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resume_auto: bool,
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
    #[serde(default)]
    pub terminal_settings: laztty_terminal_api::TerminalSettings,
    #[serde(default)]
    pub shell_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<LaunchStyle>,
}

pub(crate) fn validate_shell_env(env: &BTreeMap<String, String>) -> anyhow::Result<()> {
    anyhow::ensure!(env.len() <= 256, "shell.env supports at most 256 entries");
    let mut seen = BTreeSet::new();
    for (key, value) in env {
        anyhow::ensure!(
            !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0'),
            "shell.env contains an invalid environment entry"
        );
        let key = key.to_ascii_uppercase();
        anyhow::ensure!(
            !NAMED_PANE_ENV.contains(&key.as_str())
                && ![
                    laztty_terminal_api::RESUME_TOKEN_ENV,
                    "TERM",
                    "COLORTERM",
                    "NO_COLOR"
                ]
                .contains(&key.as_str()),
            "shell.env cannot override a terminal-controlled environment variable"
        );
        anyhow::ensure!(
            seen.insert(key),
            "shell.env contains duplicate names ignoring case"
        );
    }
    let bytes: usize = env.iter().map(|(key, value)| key.len() + value.len()).sum();
    anyhow::ensure!(bytes <= 65_536, "shell.env exceeds 64 KiB");
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub struct Reload {
    pub default_command: Vec<String>,
    pub style: LaunchStyle,
    pub palette_changed: bool,
    pub color: ColorOutput,
    pub kitty_graphics: KittyGraphicsOptions,
    #[serde(default)]
    pub terminal_settings: laztty_terminal_api::TerminalSettings,
    #[serde(default)]
    pub shell_env: BTreeMap<String, String>,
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
        self.terminal_settings.validate()?;
        validate_shell_env(&self.shell_env)?;
        self.filter.validate()
    }
}

#[derive(Serialize, Deserialize)]
pub struct LaunchStyle {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
    /// Interpolate palette indices 16–255 from the theme (`extended: "generate"`).
    #[serde(default)]
    pub generate_extended: bool,
    pub cursor: CursorShape,
    pub cursor_blinking: bool,
    pub cursor_foreground: Option<Rgb>,
    pub cursor_background: Option<Rgb>,
    pub cursor_border: Option<Rgb>,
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
pub struct RemoteAttach {
    pub name: String,
    pub expected_id: Option<String>,
    pub preferred_pane: Option<u64>,
    pub window: [u8; 16],
    pub attempt: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct QuicOffer {
    pub addr: std::net::SocketAddr,
    pub certificate: Vec<u8>,
    pub session_id: String,
    pub token: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    CreateShared {
        name: String,
        launch: Launch,
        listen: std::net::SocketAddr,
    },
    PrepareQuic {
        name: String,
        expected_id: Option<String>,
    },
    AttachRemote(RemoteAttach),
    /// First message on a dedicated local hook connection, never a view request.
    ShellJob {
        id: String,
        path: Option<String>,
    },
    Hello {
        version: u32,
        build: String,
    },
    // Authenticated SSH-stdio transport; not a request for additional privileges.
    BridgeHello {
        version: u32,
        build: String,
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
    /// Window clients process each received view before acknowledging it here.
    /// Resync still acknowledges image-cache receipt, but requests full cells.
    PollImages {
        after: u64,
        keys: Vec<crate::session_frame::ImageId>,
    },
    PollCells {
        after: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        resync: bool,
    },
    Scroll {
        layout: u64,
        scroll: WheelScroll,
    },
    /// Switch an attached connection to independent window input and view responses.
    StartWindow,
    Webview(PageRequest),
    WindowFocus {
        focused: bool,
        epoch: u64,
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
    ListViews {
        name: String,
    },
    InvokeView {
        name: String,
        session_id: String,
        view_id: u64,
        pane_id: Option<u64>,
        action: ViewAction,
    },
    ViewActionResult {
        ticket: u64,
        error: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    QuicOffer(Option<QuicOffer>),
    RetryQuic,
    Hello {
        version: u32,
        server_pid: u32,
        build: String,
        instance: String,
        /// Authenticated OS context, not a requested or negotiated feature.
        host_desktop: bool,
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
    Views(ViewList),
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
        #[serde(default)]
        select: bool,
        cwd: Option<String>,
        #[serde(default)]
        argv: Vec<String>,
    },
    NewTab {
        #[serde(default)]
        source_pane: Option<u64>,
        #[serde(default)]
        select: bool,
        #[serde(default)]
        ssh_host: Option<SshHost>,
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
    ActivateTab {
        pane_id: u64,
        tab_id: u64,
    },
    ActivateTabRelative {
        pane_id: u64,
        offset: i32,
    },
    ClosePane {
        pane_id: u64,
    },
    CloseTab {
        pane_id: u64,
    },
    ClearScrollback {
        pane_id: u64,
    },
    SendText {
        pane_id: u64,
        text: String,
    },
    GetText {
        pane_id: u64,
        lines: Option<u32>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum ControlReply {
    Panes { panes: Vec<PaneInfo> },
    Created { tab_id: u64, pane_id: u64 },
    Focused { moved: bool },
    Resized { resized: bool },
    Activated { moved: bool },
    Closed { session_ended: bool },
    Cleared {},
    Sent {},
    Text { text: String },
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
    /// The configured resume function chose `"auto"`. The server runs the
    /// candidate only when it passes the same gate as `resume: "auto"`.
    Automatic,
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
    #[serde(default)]
    pub policy_eligible: bool,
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
    pub view_action: Option<ViewInvocation>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desktop_notifications: bool,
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
                .all(|name| laztty_terminal_api::UserVars::valid_name(name)),
            "invalid user variable name"
        );
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.user_vars.is_empty() && !self.command_finished && !self.desktop_notifications
    }

    #[cfg(feature = "server")]
    pub fn accepts(&self, event: &ShellEvent) -> bool {
        match event {
            ShellEvent::DesktopNotification { .. } => self.desktop_notifications,
            ShellEvent::UserVarSet { name, .. } => {
                self.user_vars.contains(name) || self.user_vars.contains("*")
            }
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

pub(crate) const NAMED_PANE_ENV: [&str; 5] = [
    "LAZTTY_EXE",
    "LAZTTY_SESSION",
    "LAZTTY_SESSION_ID",
    "LAZTTY_PANE_ID",
    "LAZTTY_SESSION_SCOPE",
];
