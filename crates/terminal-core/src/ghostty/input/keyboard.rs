use super::*;
use crate::{KeyModifiers, Size};

fn terminal() -> Terminal {
    Terminal::new(Size::new(20, 8).unwrap()).unwrap()
}

fn assert_key(terminal: &mut Terminal, event: PhysicalKeyEvent<'_>, bytes: &[u8], release: bool) {
    assert_eq!(
        terminal.physical_key_bytes(event).unwrap(),
        Some((bytes.to_vec(), release)),
    );
}

#[test]
fn kitty_flags_follow_each_screen_and_take_precedence_over_win32_input() {
    let mut terminal = terminal();
    terminal.set_win32_input(true);
    let ctrl_i = PhysicalKeyEvent {
        key: PhysicalKey::I,
        modifiers: KeyModifiers {
            ctrl: true,
            ..Default::default()
        },
        unshifted: Some('i'),
        text: Some("i"),
        ..Default::default()
    };
    assert!(terminal.physical_key_bytes(ctrl_i).unwrap().is_none());
    terminal.write(b"\x1b[>1u\x1b[?u");
    assert_key(&mut terminal, ctrl_i, b"\x1b[105;5u", false);
    assert!(terminal.native.kitty_keyboard_flags().disambiguate());
    assert!(matches!(
        terminal.take_events().as_slice(),
        [crate::ghostty::NativeEvent::PtyWrite(bytes)] if bytes == b"\x1b[?1u"
    ));

    terminal.write(b"\x1b[?1049h");
    assert!(terminal.physical_key_bytes(ctrl_i).unwrap().is_none());
    terminal.write(b"\x1b[>2u");
    assert_key(&mut terminal, ctrl_i, b"\x1b[105;5u", true);
    terminal.write(b"\x1b[?1049l");
    assert_key(&mut terminal, ctrl_i, b"\x1b[105;5u", false);
    terminal.write(b"\x1b[<u");
    assert!(terminal.physical_key_bytes(ctrl_i).unwrap().is_none());
}

#[test]
fn event_mode_pairs_escape_events_and_keeps_plain_text_and_console_keys() {
    let mut terminal = terminal();
    terminal.write(b"\x1b[=3u");
    let a = PhysicalKeyEvent {
        key: PhysicalKey::A,
        unshifted: Some('a'),
        text: Some("a"),
        ..Default::default()
    };
    assert_key(&mut terminal, a, b"a", false);
    let enter = PhysicalKeyEvent {
        key: PhysicalKey::ENTER,
        ..Default::default()
    };
    assert_key(&mut terminal, enter, b"\r", false);
    let alt_enter = PhysicalKeyEvent {
        modifiers: KeyModifiers {
            alt: true,
            ..Default::default()
        },
        ..enter
    };
    assert_key(&mut terminal, alt_enter, b"\x1b[13;3u", false);

    let up = PhysicalKeyEvent {
        key: PhysicalKey::ARROW_UP,
        ..Default::default()
    };
    assert_key(&mut terminal, up, b"\x1b[1;1:1A", true);
    assert_key(
        &mut terminal,
        PhysicalKeyEvent {
            action: KeyAction::Repeat,
            ..up
        },
        b"\x1b[1;1:2A",
        false,
    );
    assert_key(
        &mut terminal,
        PhysicalKeyEvent {
            action: KeyAction::Release,
            ..up
        },
        b"\x1b[1;1:3A",
        false,
    );
}

#[test]
fn report_all_keys_includes_modifiers_locks_alternates_and_associated_text() {
    let mut terminal = terminal();
    terminal.write(b"\x1b[=31u");
    let changed_layout = PhysicalKeyEvent {
        key: PhysicalKey::Q,
        modifiers: KeyModifiers {
            shift: true,
            ..Default::default()
        },
        unshifted: Some('ä'),
        text: Some("Ä"),
        ..Default::default()
    };
    assert_key(
        &mut terminal,
        changed_layout,
        b"\x1b[228:196:113;2;196u",
        true,
    );
    assert_key(
        &mut terminal,
        PhysicalKeyEvent {
            action: KeyAction::Repeat,
            ..changed_layout
        },
        b"\x1b[228:196:113;2:2;196u",
        false,
    );
    assert_key(
        &mut terminal,
        PhysicalKeyEvent {
            action: KeyAction::Release,
            ..changed_layout
        },
        b"\x1b[228:196:113;2:3u",
        false,
    );
    let right_super = PhysicalKeyEvent {
        key: PhysicalKey::META_RIGHT,
        modifiers: KeyModifiers {
            super_key: true,
            right_super: true,
            caps_lock: true,
            num_lock: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_key(&mut terminal, right_super, b"\x1b[57450;201u", true);
    let enter = PhysicalKeyEvent {
        key: PhysicalKey::ENTER,
        ..Default::default()
    };
    assert_key(&mut terminal, enter, b"\x1b[13u", true);
    let preedit = PhysicalKeyEvent {
        composing: true,
        ..changed_layout
    };
    assert_key(&mut terminal, preedit, b"", false);
}

#[test]
fn associated_text_grows_the_native_buffer_and_ime_uses_key_zero() {
    let mut terminal = terminal();
    let commit = "日🦀e\u{301}";
    assert_eq!(terminal.ime_commit_bytes(commit), commit.as_bytes());
    terminal.write(b"\x1b[=8u");
    assert_eq!(terminal.ime_commit_bytes(commit), commit.as_bytes());
    let text_only = PhysicalKeyEvent {
        text: Some(commit),
        ..Default::default()
    };
    assert_key(&mut terminal, text_only, commit.as_bytes(), false);
    terminal.write(b"\x1b[=31u");
    assert_eq!(
        terminal.ime_commit_bytes("日🦀e\u{301}\n\u{009b}"),
        b"\x1b[0;;26085:129408:101:769u",
    );
    assert!(terminal.ime_commit_bytes("\0\n").is_empty());
    assert_key(
        &mut terminal,
        text_only,
        b"\x1b[0;;26085:129408:101:769u",
        false,
    );
    {
        let long_text = "界".repeat(40);
        let event = PhysicalKeyEvent {
            key: PhysicalKey::A,
            unshifted: Some('a'),
            text: Some(&long_text),
            ..Default::default()
        };
        let expected = format!("\x1b[97;;30028{}u", ":30028".repeat(39));
        assert!(expected.len() > 128);
        assert_key(&mut terminal, event, expected.as_bytes(), true);
    }
    let next = PhysicalKeyEvent {
        key: PhysicalKey::F25,
        ..Default::default()
    };
    assert_key(&mut terminal, next, b"\x1b[57388u", true);
}
