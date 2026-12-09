use crate::{PhysicalKey, vt};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KittyKeyboardFlags(pub(crate) vt::KittyKeyFlags);

impl KittyKeyboardFlags {
    pub fn is_empty(self) -> bool {
        self.0 == vt::KITTY_KEY_DISABLED
    }

    pub fn report_event_types(self) -> bool {
        self.0 & vt::KITTY_KEY_REPORT_EVENTS != 0
    }

    pub fn report_all_keys(self) -> bool {
        self.0 & vt::KITTY_KEY_REPORT_ALL != 0
    }

    pub fn disambiguate(self) -> bool {
        self.0 & vt::KITTY_KEY_DISAMBIGUATE != 0
    }

    pub fn report_associated_text(self) -> bool {
        self.0 & vt::KITTY_KEY_REPORT_ASSOCIATED != 0
    }
}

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

impl KeyModifiers {
    pub(crate) fn native(self) -> vt::Mods {
        (u16::from(self.shift) * vt::MODS_SHIFT)
            | (u16::from(self.alt) * vt::MODS_ALT)
            | (u16::from(self.ctrl) * vt::MODS_CTRL)
            | (u16::from(self.super_key) * vt::MODS_SUPER)
            | (u16::from(self.caps_lock) * vt::MODS_CAPS_LOCK)
            | (u16::from(self.num_lock) * vt::MODS_NUM_LOCK)
            | (u16::from(self.shift && self.right_shift) * vt::MODS_SHIFT_SIDE)
            | (u16::from(self.alt && self.right_alt) * vt::MODS_ALT_SIDE)
            | (u16::from(self.ctrl && self.right_ctrl) * vt::MODS_CTRL_SIDE)
            | (u16::from(self.super_key && self.right_super) * vt::MODS_SUPER_SIDE)
    }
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
