use ghostty_vt_rs_sys as vt;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Layout-independent key codes supported by the terminal encoder.
pub use vt::Key as PhysicalKey;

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

    pub(crate) fn disambiguate(self) -> bool {
        self.0 & vt::KITTY_KEY_DISAMBIGUATE != 0
    }

    pub(crate) fn report_associated_text(self) -> bool {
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
    pub key: PhysicalKey::Type,
    pub action: KeyAction,
    pub modifiers: KeyModifiers,
    pub consumed_modifiers: KeyModifiers,
    /// Printable codepoint in the current keyboard layout without modifiers.
    pub unshifted: Option<char>,
    /// Produced text before Ctrl or Alt control sequences are applied.
    pub text: Option<&'a str>,
    pub composing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyDispatch {
    /// The caller should use its existing legacy input path.
    Legacy,
    /// The negotiated protocol handled the key, possibly without emitting bytes.
    Handled { report_release: bool },
}

/// Kitty's pure text event. The pinned Ghostty encoder emits raw text when
/// no key code is available, so only this part of the protocol is encoded here.
pub(crate) fn associated_text_bytes(text: &str) -> Vec<u8> {
    let mut codepoints = text.chars().filter(|ch| !ch.is_control());
    let Some(first) = codepoints.next() else {
        return Vec::new();
    };
    let mut bytes = format!("\x1b[0;;{}", u32::from(first));
    for ch in codepoints {
        write!(bytes, ":{}", u32::from(ch)).unwrap();
    }
    bytes.push('u');
    bytes.into_bytes()
}

/// ConPTY's fallback translation through the keyboard layout loses characters
/// with no corresponding key (box drawing, Powerline, supplementary planes).
pub(crate) fn text_bytes(text: &str, win32_input: bool) -> Vec<u8> {
    if !win32_input || text.is_ascii() {
        return text.as_bytes().to_vec();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut utf16 = [0; 2];
            let units = ch.encode_utf16(&mut utf16);
            // A translated WM_CHAR supplies text without a physical key.
            // Keep surrogate halves adjacent and deliver each code unit once.
            for unit in units.iter() {
                write!(out, "\x1b[0;0;{unit};1;0;1_").unwrap();
            }
            // A release between identical BMP characters prevents ConPTY from
            // collapsing them into one KEY_EVENT with a repeat count. For a
            // supplementary scalar, replaying its pair on release duplicates
            // text in clients that assemble surrogate pairs from input records.
            if units.len() == 1 {
                write!(out, "\x1b[0;0;{};0;0;1_", units[0]).unwrap();
            }
        }
    }
    out.into_bytes()
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Modifiers {
    fn bits(self) -> u8 {
        self.shift as u8 | ((self.alt as u8) << 1) | ((self.ctrl as u8) << 2)
    }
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

pub(crate) fn win32_key(key: Key, mods: Modifiers) -> Vec<u8> {
    let (vk, scan, uc, enhanced) = match key {
        Key::Escape => (0x1b, 0x01, 27, false),
        Key::Tab => (0x09, 0x0f, 9, false),
        Key::Enter => (0x0d, 0x1c, 13, false),
        Key::Backspace => (0x08, 0x0e, if mods.ctrl { 127 } else { 8 }, false),
        Key::ControlLetter { letter, scan } if letter.is_ascii_uppercase() => {
            (letter, scan, letter & 31, false)
        }
        Key::ControlLetter { .. } => return Vec::new(),
        Key::Space => (0x20, 0x39, if mods.ctrl { 0 } else { 32 }, false),
        Key::Home => (0x24, 0x47, 0, true),
        Key::Up => (0x26, 0x48, 0, true),
        Key::PageUp => (0x21, 0x49, 0, true),
        Key::Left => (0x25, 0x4b, 0, true),
        Key::Right => (0x27, 0x4d, 0, true),
        Key::End => (0x23, 0x4f, 0, true),
        Key::Down => (0x28, 0x50, 0, true),
        Key::PageDown => (0x22, 0x51, 0, true),
        Key::Insert => (0x2d, 0x52, 0, true),
        Key::Delete => (0x2e, 0x53, 0, true),
        Key::Function(n @ 1..=24) => (0x70 + n - 1, 0, 0, false),
        Key::Function(_) => return Vec::new(),
    };
    let state = (u16::from(mods.shift) * 16)
        | (u16::from(mods.ctrl) * 8)
        | (u16::from(mods.alt) * 2)
        | (u16::from(enhanced) * 256);
    format!("\x1b[{vk};{scan};{uc};1;{state};1_\x1b[{vk};{scan};{uc};0;{state};1_").into_bytes()
}

pub(crate) fn modified_space(mods: Modifiers) -> Vec<u8> {
    format!("\x1b[32;{}u", 1 + mods.bits()).into_bytes()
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

pub(crate) fn paste_bytes(text: &str, bracketed: bool, win32_input: bool) -> Vec<u8> {
    if win32_input && !bracketed && text.contains(['\n', '\r']) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut output = Vec::new();
        for (index, line) in normalized.split('\n').enumerate() {
            if index != 0 {
                // Native Windows line editors (Reedline, PSReadLine) use
                // Shift+Return to insert a line break into their edit buffer.
                output.extend(win32_key(
                    Key::Enter,
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                ));
            }
            output.extend(text_bytes(line, true));
        }
        return output;
    }
    let paste = if bracketed {
        let safe = text.replace(['\x1b', '\u{3}', '\u{9b}'], "");
        format!("\x1b[200~{safe}\x1b[201~")
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r")
    };
    text_bytes(&paste, win32_input)
}
