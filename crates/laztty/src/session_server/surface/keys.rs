use anyhow::Result;
use laztty_core::{Key, Modifiers, TerminalSession};
use laztty_surface::ForwardChord;
pub(super) fn forward(
    session: &TerminalSession,
    chord: &ForwardChord,
    scan: u8,
    repeats: u16,
    translated: Option<char>,
) -> Result<()> {
    let mut mods = Modifiers::default();
    for modifier in chord.mods() {
        match modifier.as_str() {
            "alt" => mods.alt = true,
            "ctrl" => mods.ctrl = true,
            "shift" => mods.shift = true,
            // The terminal's key encoding has no Super modifier.
            "meta" => (),
            _ => return Ok(()),
        }
    }
    let name = chord.key();
    if let Some(key) = forwarded_named_key(name, mods, scan) {
        for _ in 0..repeats.max(1) {
            session.key(key, mods)?;
        }
    } else if let Some(character) = translated.or_else(|| match name.as_bytes() {
        [byte] if byte.is_ascii_graphic() => Some(char::from(if mods.shift {
            byte.to_ascii_uppercase()
        } else {
            *byte
        })),
        _ => None,
    }) {
        let mut text = String::with_capacity(usize::from(repeats.max(1)) * 2);
        for _ in 0..repeats.max(1) {
            if mods.alt {
                text.push('\x1b');
            }
            text.push(character);
        }
        session.text(&text)?;
    }
    Ok(())
}

fn forwarded_named_key(name: &str, mods: Modifiers, scan: u8) -> Option<Key> {
    Some(match name {
        "tab" | "backtab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        " " | "space" => Key::Space,
        "down" => Key::Down,
        "up" => Key::Up,
        "left" => Key::Left,
        "right" => Key::Right,
        "pagedown" => Key::PageDown,
        "pageup" => Key::PageUp,
        "home" => Key::Home,
        "end" => Key::End,
        "enter" => Key::Enter,
        "backspace" => Key::Backspace,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        _ if mods.ctrl && matches!(name.as_bytes(), [b'a'..=b'z']) => Key::ControlLetter {
            letter: name.as_bytes()[0].to_ascii_uppercase(),
            scan,
        },
        _ => {
            let number: u8 = name.strip_prefix('f')?.parse().ok()?;
            if !(1..=12).contains(&number) {
                return None;
            }
            Key::Function(number)
        }
    })
}
