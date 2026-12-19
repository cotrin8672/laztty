//! Shared session transport and display snapshots. No OS handles, PTY, GUI,
//! or Ghostty state. Callers choose the codec after negotiating features;
//! framing, byte budgets and payload validation remain here.
#![forbid(unsafe_code)]

mod clipboard;
mod codec;
pub mod frame;
mod snapshot;
mod view;
mod window;

pub use clipboard::{
    CLIPBOARD_PART_BYTES, ClipboardPart, ClipboardParts, ClipboardReadPrompt, ClipboardWrite,
    LEGACY_CLIPBOARD_BYTES, clipboard_part,
};
pub use codec::{LIMIT, WireCodec, read, read_with, write, write_with};
use codec::{LimitedBody, read_body_with, read_length, write_body};
pub use snapshot::{DormantPane, DormantState, PaneFrame, ScrollAck, Snapshot, fits_cell_limit};
#[cfg(any(test, feature = "test-support"))]
pub use view::{read_view, write_view};
pub use view::{read_view_with, write_legacy_view, write_view_with};
pub use window::{Lane, WindowReader, write_window};

pub const VERSION: u32 = 2;
/// The server accepts `Command::KittyDnd` and sends `WindowReply::dnd`.
pub const FEATURE_KITTY_DND: &str = "kitty-dnd";
/// The server accepts `Command::AdjustPane`.
pub const FEATURE_ADJUST_PANE: &str = "adjust-pane";
pub const FEATURE_HISTORY: &str = "history-actions-v1";
pub const FEATURE_LOCAL_PASTE: &str = "local-clipboard-paste-v1";
/// The local owner can separately consent to an offline APC page in one pane.
pub const FEATURE_ORZMA_APC: &str = "orzma-apc-offline-v2";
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
