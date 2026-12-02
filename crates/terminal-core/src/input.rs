use alacritty_terminal::term::TermMode;
use std::fmt::Write as _;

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

#[derive(Clone, Copy, Debug, Default)]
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

#[derive(Clone, Copy, Debug)]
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

pub(crate) fn key_bytes(key: Key, mods: Modifiers, app_cursor: bool) -> Vec<u8> {
    let param = 1 + mods.bits();
    let cursor_key = |code, application| match (param, application) {
        (1, true) => format!("\x1bO{code}"),
        (1, false) => format!("\x1b[{code}"),
        _ => format!("\x1b[1;{param}{code}"),
    };
    let numbered = |number| {
        if param == 1 {
            format!("\x1b[{number}~")
        } else {
            format!("\x1b[{number};{param}~")
        }
    };
    let seq = match key {
        Key::Up => cursor_key('A', app_cursor),
        Key::Down => cursor_key('B', app_cursor),
        Key::Right => cursor_key('C', app_cursor),
        Key::Left => cursor_key('D', app_cursor),
        Key::Home => cursor_key('H', app_cursor),
        Key::End => cursor_key('F', app_cursor),
        Key::Insert => numbered(2),
        Key::Delete => numbered(3),
        Key::PageUp => numbered(5),
        Key::PageDown => numbered(6),
        Key::Function(n @ 1..=4) => cursor_key(char::from(b'P' + n - 1), true),
        Key::Function(n @ 5..=12) => numbered([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        Key::Function(_) => return Vec::new(),
        Key::Tab if mods.shift => "\x1b[Z".into(),
        special => {
            let b = match special {
                Key::Enter => b'\r',
                Key::Tab => b'\t',
                Key::ControlLetter { letter, .. } if letter.is_ascii_uppercase() => letter & 31,
                Key::ControlLetter { .. } => return Vec::new(),
                Key::Space => {
                    if mods.ctrl {
                        0
                    } else {
                        b' '
                    }
                }
                Key::Backspace => {
                    if mods.ctrl {
                        8
                    } else {
                        127
                    }
                }
                _ => 27,
            };
            return if mods.alt { vec![27, b] } else { vec![b] };
        }
    };
    seq.into_bytes()
}

pub(crate) fn modified_space(mods: Modifiers) -> Vec<u8> {
    format!("\x1b[32;{}u", 1 + mods.bits()).into_bytes()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug)]
pub enum MouseEvent {
    Press(MouseButton),
    Release(MouseButton),
    Move(Option<MouseButton>),
    WheelUp,
    WheelDown,
}

pub(crate) fn mouse_bytes(
    event: MouseEvent,
    col: u16,
    row: u16,
    mods: Modifiers,
    mode: TermMode,
) -> Vec<u8> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return vec![];
    }
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let code = match event {
        MouseEvent::Press(b) => b as u8,
        MouseEvent::Release(b) => {
            if sgr {
                b as u8
            } else {
                3
            }
        }
        MouseEvent::Move(button) => {
            if !(mode.contains(TermMode::MOUSE_MOTION)
                || (button.is_some() && mode.contains(TermMode::MOUSE_DRAG)))
            {
                return vec![];
            }
            32 + button.map_or(3, |b| b as u8)
        }
        MouseEvent::WheelUp => 64,
        MouseEvent::WheelDown => 65,
    } + (mods.bits() << 2);
    if sgr {
        let suffix = if matches!(event, MouseEvent::Release(_)) {
            'm'
        } else {
            'M'
        };
        return format!(
            "\x1b[<{code};{};{}{suffix}",
            u32::from(col) + 1,
            u32::from(row) + 1
        )
        .into_bytes();
    }
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    let max = if utf8 { 2014 } else { 222 };
    if col > max || row > max {
        return vec![];
    }
    let mut seq = vec![27, b'[', b'M', code + 32];
    for v in [col + 33, row + 33] {
        if utf8 {
            seq.extend_from_slice(
                char::from_u32(v.into())
                    .unwrap()
                    .encode_utf8(&mut [0; 4])
                    .as_bytes(),
            );
        } else {
            seq.push(v as u8);
        }
    }
    seq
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
