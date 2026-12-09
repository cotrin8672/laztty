//! Typed Rust bindings for the pinned libghostty-vt ABI.
mod clipboard;
mod formatter;
mod grid;
mod images;
mod input;
mod native;
mod physical_key;
mod pin;
mod program_status;
mod properties;
mod render_state;
mod selection;
mod style;
mod values;
mod writer;

use anyhow::{Result, ensure};
use ghostty_vt_rs_sys as vt;

pub use clipboard::{
    ClipboardBackend, ClipboardCommand, ClipboardData, ClipboardError, ClipboardFormat,
    MAX_CLIPBOARD_BYTES, password,
};
pub use grid::{GridPoint, GridRef, GridSpace, TextCell};
pub use input::{
    KeyAction, KeyModifiers, KittyKeyboardFlags, Modifiers, MouseButton, MouseEvent, MousePixels,
    PhysicalKeyEvent,
};
pub use native::{
    ApcBoundary, ApcWrite, ApcWriteError, HISTORY_LINES, NativeEvent, NativeTerminal as Terminal,
    SemanticPrompt,
};
pub use physical_key::PhysicalKey;
pub use pin::Pin;
pub use program_status::{ProgramStatusRecord, ProgramStatusReport, ProgramStatusState};
pub use render_state::{
    GraphemeRead, Overscan, PackedCell, PackedRow, RenderCell, RenderCells, RenderCursor,
    RenderRow, RenderRows, RenderSnapshot,
};
pub use selection::{SelectionKind, SelectionRange, SelectionSnapshot};
pub use style::{CellWidth, RenderColors, Style};
pub use values::{
    CursorShape, Image, ImageLayer, ImagePlacement, Modes, ProgressState, Rgb, TerminalProgress,
    UnderlineStyle,
};

pub const SYNCHRONIZED_OUTPUT_MODE: u16 = 2026;

#[derive(Clone, Copy)]
pub enum Scroll {
    Delta(i32),
    Prompts(i16),
    Row(usize),
    Top,
    Bottom,
}

#[derive(Clone, Copy)]
pub struct Scrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

fn check(result: vt::Result::Type, context: &str) -> Result<()> {
    ensure!(
        result == vt::Result::SUCCESS,
        "libghostty-vt could not {context} ({result})"
    );
    Ok(())
}
