use crate::PhysicalKey;
use libghostty_vt::key::{KittyKeyFlags, Mods};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyKeyboardFlags(pub(crate) KittyKeyFlags);

impl Default for KittyKeyboardFlags {
    fn default() -> Self {
        Self(KittyKeyFlags::DISABLED)
    }
}

impl KittyKeyboardFlags {
    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    pub fn report_event_types(self) -> bool {
        self.0.contains(KittyKeyFlags::REPORT_EVENTS)
    }

    pub fn report_all_keys(self) -> bool {
        self.0.contains(KittyKeyFlags::REPORT_ALL)
    }

    pub fn disambiguate(self) -> bool {
        self.0.contains(KittyKeyFlags::DISAMBIGUATE)
    }

    pub fn report_associated_text(self) -> bool {
        self.0.contains(KittyKeyFlags::REPORT_ASSOCIATED)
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
    pub(crate) fn native(self) -> Mods {
        // Side bits are only meaningful with their modifier, so never send one alone.
        [
            (self.shift, Mods::SHIFT),
            (self.alt, Mods::ALT),
            (self.ctrl, Mods::CTRL),
            (self.super_key, Mods::SUPER),
            (self.caps_lock, Mods::CAPS_LOCK),
            (self.num_lock, Mods::NUM_LOCK),
            (self.shift && self.right_shift, Mods::SHIFT_SIDE),
            (self.alt && self.right_alt, Mods::ALT_SIDE),
            (self.ctrl && self.right_ctrl, Mods::CTRL_SIDE),
            (self.super_key && self.right_super, Mods::SUPER_SIDE),
        ]
        .into_iter()
        .filter(|(set, _)| *set)
        .fold(Mods::empty(), |mods, (_, bit)| mods | bit)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_bits_require_their_modifier() {
        let right_only = KeyModifiers {
            right_shift: true,
            right_alt: true,
            right_ctrl: true,
            right_super: true,
            ..KeyModifiers::default()
        };
        assert_eq!(right_only.native(), Mods::empty());
        let right_ctrl = KeyModifiers {
            ctrl: true,
            right_ctrl: true,
            caps_lock: true,
            ..KeyModifiers::default()
        };
        assert_eq!(
            right_ctrl.native(),
            Mods::CTRL | Mods::CTRL_SIDE | Mods::CAPS_LOCK
        );
    }
}
