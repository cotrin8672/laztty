//! Laztty terminal types and host policy backed by libghostty-vt.
#![forbid(unsafe_code)]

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

pub use clipboard::{
    ClipboardBackend, ClipboardCommand, ClipboardData, ClipboardError, ClipboardFormat, password,
};
pub use grid::{GridPoint, GridRef, GridSpace, TextCell};
pub use input::{
    KeyAction, KeyModifiers, KittyKeyboardFlags, Modifiers, MouseButton, MouseEvent, MousePixels,
    PhysicalKeyEvent,
};
pub use libghostty_vt::text_sizing::{AVAILABLE as TEXT_SIZING_AVAILABLE, SizedCell};
pub use native::{
    ApcBoundary, ApcWrite, ApcWriteError, HISTORY_LINES, KittyGraphicsOptions, NativeEvent,
    NativeTerminal as Terminal, SemanticPrompt, SnapshotCell, TextSnapshot, TextSnapshotRow,
};
pub use physical_key::PhysicalKey;
pub use pin::Pin;
pub use program_status::{ProgramStatusRecord, ProgramStatusReport, ProgramStatusState};
pub use render_state::{
    CellContent, DecodedCell, LazyRenderCells, Overscan, PackedCell, PackedRow, RenderCell,
    RenderCells, RenderCursor, RenderRow, RenderRows, RenderSnapshot, StyleId,
};
pub use selection::{SelectionKind, SelectionRange, SelectionSnapshot};
pub use style::{CellWidth, RenderColors, Style, generated_palette};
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
