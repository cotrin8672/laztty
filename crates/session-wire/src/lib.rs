//! Shared session transport and display snapshots. No OS handles, PTY, GUI,
//! or Ghostty state. JSON introduces a same-build peer; CBOR carries the session.
//! Framing, byte budgets and payload validation remain here.
#![forbid(unsafe_code)]

mod clipboard;
mod codec;
pub mod frame;
mod snapshot;
mod window;

pub use clipboard::{
    CLIPBOARD_PART_BYTES, ClipboardPart, ClipboardParts, ClipboardReadPrompt, ClipboardWrite,
    LEGACY_CLIPBOARD_BYTES, clipboard_part,
};
use codec::read_length;
pub use codec::{LIMIT, WireCodec, read, read_with, write, write_with};
pub use snapshot::{DormantPane, DormantState, PaneFrame, ScrollAck, Snapshot, fits_cell_limit};
pub use window::{Lane, WindowReader, write_window};

pub const VERSION: u32 = 3;
