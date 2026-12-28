//! Page input after terminal shortcut resolution and viewport hit testing.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pointer {
    Move,
    Leave,
    Button {
        button: Button,
        down: bool,
    },
    /// Positive X scrolls left and positive Y scrolls up.
    Wheel {
        x: i32,
        y: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    Down { repeat: bool },
    Up,
    Character,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Input {
    /// Physical pixels relative to the full, unclipped page.
    Pointer {
        x: i32,
        y: i32,
        event: Pointer,
        modifiers: Modifiers,
        left: bool,
        middle: bool,
        right: bool,
    },
    Key {
        event: Key,
        /// DOM keyCode on down/up or one UTF-16 code unit for a character.
        code: u16,
        /// Native scan code when available, zero for standalone text.
        scan: u32,
        modifiers: Modifiers,
    },
}
