//! Shared session transport and display snapshots. No OS handles, PTY, GUI,
//! or Ghostty state. JSON introduces a same-build peer; CBOR carries the session.
//! Framing, byte budgets and payload validation remain here.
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
use codec::{read_body_with, read_length, write_body};
pub use snapshot::{DormantPane, DormantState, PaneFrame, ScrollAck, Snapshot, fits_cell_limit};
#[cfg(any(test, feature = "test-support"))]
pub use view::{read_view, write_view};
pub use view::{read_view_with, write_view_with};
pub use window::{Lane, WindowReader, write_window};

pub const VERSION: u32 = 3;
