use std::fmt::Write as _;

/// Layout-independent key codes supported by the terminal encoder.
pub use laztty_ghostty::{
    KeyAction, KeyModifiers, KittyKeyboardFlags, Modifiers, MouseButton, MouseEvent, MousePixels,
    PhysicalKey, PhysicalKeyEvent,
};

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
    // ConPTY buffers a trailing raw ESC as the start of another VT sequence.
    // Frame literal trailing Esc keys when it has negotiated Win32 input;
    // complete VT sequences and ordinary PTYs keep their original bytes.
    if win32_input && text.ends_with('\x1b') {
        let body = text.trim_end_matches('\x1b');
        let mut bytes = text_bytes(body, true);
        let escape = win32_key(Key::Escape, Modifiers::default());
        for _ in body.len()..text.len() {
            bytes.extend_from_slice(&escape);
        }
        return bytes;
    }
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

pub use laztty_terminal_api::Key;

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
    let bits = u8::from(mods.shift) | (u8::from(mods.alt) << 1) | (u8::from(mods.ctrl) << 2);
    format!("\x1b[32;{}u", 1 + bits).into_bytes()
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
