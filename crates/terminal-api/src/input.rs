use crate::PhysicalKey;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyAction {
    #[default]
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub super_key: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
    pub right_shift: bool,
    pub right_alt: bool,
    pub right_ctrl: bool,
    pub right_super: bool,
}

impl From<Modifiers> for KeyModifiers {
    fn from(mods: Modifiers) -> Self {
        Self {
            shift: mods.shift,
            alt: mods.alt,
            ctrl: mods.ctrl,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhysicalKeyEvent<'a> {
    pub key: PhysicalKey,
    pub action: KeyAction,
    pub modifiers: KeyModifiers,
    pub consumed_modifiers: KeyModifiers,
    /// Printable codepoint in the current keyboard layout without modifiers.
    pub unshifted: Option<char>,
    /// Produced text before Ctrl or Alt control sequences are applied.
    pub text: Option<&'a str>,
    pub composing: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum MouseEvent {
    Press(MouseButton),
    Release(MouseButton),
    Move(Option<MouseButton>),
    WheelUp,
    WheelDown,
}

/// Physical pointer position relative to the pane's text origin, with its cell size.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct MousePixels {
    pub x: u32,
    pub y: u32,
    pub cell_width: u32,
    pub cell_height: u32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    Function(u8),
    Enter,
    Tab,
    Backspace,
    Space,
    Escape,
    ControlLetter { letter: u8, scan: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Block,
    Word,
    Line,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum SelectionGesture {
    Start,
    Word,
    Line,
    Block,
    Shift { block: bool },
    Extend,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct SelectionHit {
    pub col: u16,
    pub row: i32,
    pub right: bool,
    pub scroll_offset: u32,
    pub screen_revision: u64,
    pub gesture: SelectionGesture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CopyMotion {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
    FirstOccupied,
    High,
    Middle,
    Low,
    SemanticLeft,
    SemanticRight,
    SemanticLeftEnd,
    SemanticRightEnd,
    WordLeft,
    WordRight,
    WordLeftEnd,
    WordRightEnd,
    Bracket,
    ParagraphUp,
    ParagraphDown,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum CopyCommand {
    Start,
    Close,
    Motion(CopyMotion),
    StartOfLine,
    EndOfContent,
    NextLine,
    HistoryTop,
    HistoryBottom,
    // Signed half-pages. Two half-pages move one full viewport.
    Page(i8),
    CellSelection,
    LineSelection,
    BlockSelection,
    StartJump { forward: bool, before: bool },
    CancelJump,
    RepeatJump { reverse: bool },
    OtherEnd { horizontal: bool },
}
