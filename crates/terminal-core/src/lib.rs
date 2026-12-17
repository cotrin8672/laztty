//! A shell attached to a native pseudoterminal and a Ghostty VT grid.
#![deny(unsafe_code)]
mod clipboard;
mod control_strings;
#[cfg(feature = "resume-fuzzing")]
#[doc(hidden)]
pub use control_strings::check_resume_stream;
mod copy_mode;
mod directory;
mod fractional_scroll;
mod frame;
mod ghostty;
mod input;
#[cfg(windows)]
mod interrupt;
mod kitty_drop;
#[cfg(windows)]
mod launcher;
mod links;
pub use links::{underline_link, web_address};
mod multiple_cursors;
pub use multiple_cursors::{ExtraCursor, MAX_EXTRA_CURSORS};
mod program_status;
mod progress;
mod screen;
mod search;
mod selection;
mod session;
#[cfg(test)]
mod tests;
mod user_vars;
mod webview_placement;
mod worker;

pub use clipboard::{ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat};
pub use copy_mode::{CopyCommand, CopyMotion};
pub use frame::*;
pub use ghostty::{SelectionGesture, SelectionHit};
pub use input::{
    Key, KeyAction, KeyDispatch, KeyModifiers, KittyKeyboardFlags, Modifiers, MouseButton,
    MouseEvent, MousePixels, PhysicalKey, PhysicalKeyEvent,
};
#[cfg(windows)]
pub use interrupt::process_parents;
pub use kitty_drop::{
    DndBytes, DndEvent, DndInput, DndKey, KittyDndPort, KittyDropPosition, KittyDropStatus,
};
#[cfg(windows)]
pub use launcher::resume_command_line;
pub use laztty_display::SmolStr;
pub use laztty_ghostty::KittyGraphicsOptions;
pub use progress::{ProgressState, TerminalProgress};
pub use search::{HistorySearch, MatchType};
pub use selection::SelectionKind;
pub use user_vars::UserVars;
#[cfg(feature = "apc-fuzzing")]
#[doc(hidden)]
pub use webview_placement::check_apc_stream;
pub use webview_placement::{
    AnchorKind, InlineTicket, RelativeTo, SurfaceLayout, SurfaceUpdate, WebviewChange,
    WebviewError, WebviewPlacement, WebviewState,
};
pub use worker::{ClipboardReadRequest, lock_or_recover, read_or_recover, write_or_recover};

pub(crate) use laztty_ghostty::Scroll;
pub(crate) use screen::Screen;

use anyhow::{Result, ensure};
use portable_pty::{ChildKiller, MasterPty, PtySize};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

#[derive(Clone, Copy)]
struct Size {
    cols: u16,
    rows: u16,
}

impl Size {
    fn new(cols: u16, rows: u16) -> Result<Self> {
        ensure!(
            (2..=32767).contains(&cols) && (1..=32767).contains(&rows),
            "invalid terminal dimensions {cols}x{rows}"
        );
        Ok(Self { cols, rows })
    }

    fn pty(self) -> PtySize {
        PtySize {
            cols: self.cols,
            rows: self.rows,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

struct Shared {
    display: Mutex<worker::PublishedDisplay>,
    frame_mode: FrameMode,
    notify: Box<dyn Fn(TerminalEvent) + Send + Sync>,
    pending: AtomicBool,
    output_interval_ns: AtomicU32,
    input_revision: AtomicU64,
    ended: AtomicBool,
}

impl Shared {
    fn dirty(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            (self.notify)(TerminalEvent::Output);
        }
    }
}

type Master = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;

/// Set only by the session server for an eligible local PTY.
pub const RESUME_TOKEN_ENV: &str = "OSC7577_TOKEN";

/// The caller's environment is untrusted. The server-issued value is separate.
#[derive(Clone, Copy)]
pub struct LauncherEnvironment<'a> {
    pub entries: &'a [(String, String)],
    pub resume_token: Option<&'a str>,
    /// An approved absolute Windows executable. Preserve the original argv[0]
    /// and bypass normal executable discovery when this is set.
    pub resume_image: Option<&'a std::path::Path>,
}

pub struct TerminalSession {
    #[cfg(windows)]
    interrupt: Option<Arc<interrupt::InterruptWatch>>,
    shared: Arc<Shared>,
    worker: Arc<worker::Worker>,
    master: Master,
    writer: mpsc::Sender<Vec<u8>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
}

/// Events emitted from the PTY output thread.
pub enum TerminalEvent {
    Output,
    /// UTF-8 text from OSC 52. Empty text clears the system clipboard.
    ClipboardWrite(String),
    /// An OSC 52 query of the standard clipboard. Dropping the request
    /// releases it without a reply; a later query supersedes it.
    ClipboardRead(ClipboardReadRequest),
    /// OSC 72 drag and drop for the GUI attachment owner (0 for a direct window).
    KittyDnd {
        owner: u64,
        event: DndEvent,
    },
    Shell(ShellEvent),
    /// Unverified OSC 7577 bytes. Only a local receiver with the pane's
    /// independent key can authenticate them. Never forward to shell subscribers.
    ProgramResume(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellEvent {
    /// An accepted OSC 1337 SetUserVar, including assignments of the same value.
    UserVarSet { name: String, value: String },
    /// A reported OSC 133 exit code after the shell started command output.
    CommandFinished { exit_code: i32 },
}

/// How consumers obtain a terminal viewport, independently of the child environment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameMode {
    /// Publish complete snapshots for consumers that cannot wait on the worker.
    #[default]
    Cache,
    /// Let the session's views request cells when they need them.
    OnDemand,
}

pub struct TerminalHooks<F> {
    /// Runs on the terminal worker. Synchronous calls back into the same worker
    /// are rejected; view reads can fall back to the last completed frame.
    pub notify: F,
    pub frame_mode: FrameMode,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    pub kitty_graphics: KittyGraphicsOptions,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorOutput {
    #[default]
    Auto,
    Always,
    Never,
}

/// Whether portable-pty loaded the ConPTY DLL shipped alongside this exe.
/// Call after opening the PTY.
#[cfg(windows)]
#[doc(hidden)]
#[allow(unsafe_code)]
pub fn bundled_conpty_loaded() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let dll = executable.with_file_name("conpty.dll");
    let path: Vec<_> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The string is terminated. GetModuleHandleW does not load a DLL.
    unsafe { !GetModuleHandleW(path.as_ptr()).is_null() }
}
