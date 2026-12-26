mod wire_abi;

use super::*;

#[test]
fn v1_drag_payload_retains_the_json_and_binary_encodings() {
    let data = DndBytes(vec![0, 255, 254, 1]);
    assert_eq!(serde_json::to_string(&data).unwrap(), r#""AP/+AQ==""#);
    for json in [r#""AP/+AQ==""#, r#""AP/+AQ""#] {
        assert_eq!(serde_json::from_str::<DndBytes>(json).unwrap(), data);
    }
    assert!(serde_json::from_str::<DndBytes>(r#""%""#).is_err());
    let mut bytes = Vec::new();
    ciborium::into_writer(&data, &mut bytes).unwrap();
    assert_eq!(bytes, [0x44, 0, 255, 254, 1]);
    assert_eq!(
        ciborium::from_reader::<DndBytes, _>(&bytes[..]).unwrap(),
        data
    );
}

#[test]
fn key_values_and_shell_events_do_not_depend_on_the_native_encoder() {
    let mods = KeyModifiers::from(Modifiers {
        shift: true,
        ctrl: true,
        alt: false,
    });
    assert!(mods.shift && mods.ctrl && !mods.alt && !mods.right_ctrl);
    for (key, code) in [
        (PhysicalKey::ENTER, 58),
        (PhysicalKey::PASTE, 175),
        (PhysicalKey::from_code(u32::MAX), u32::MAX),
    ] {
        assert_eq!(key.code(), code);
    }
    let event = ShellEvent::CommandFinished { exit_code: 42 };
    let json = r#"{"kind":"command_finished","exit_code":42}"#;
    assert_eq!(serde_json::to_string(&event).unwrap(), json);
    assert_eq!(serde_json::from_str::<ShellEvent>(json).unwrap(), event);
}

#[test]
fn only_valid_local_launches_can_enable_local_media() {
    let mut opts: KittyGraphicsOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(opts.image_storage_mib, 64);
    assert!(!opts.allow_local_media);
    opts.allow_local_media = true;
    assert!(opts.for_local_pty(true).allow_local_media);
    assert!(!opts.for_local_pty(false).allow_local_media);
    for limit in [0, 1, 256, 257] {
        opts.image_storage_mib = limit;
        assert_eq!(opts.validate().is_ok(), matches!(limit, 1..=256));
    }
}

#[test]
fn rejected_or_disabled_drop_does_not_claim_an_operation() {
    use KittyDropStatus::*;
    assert_eq!(
        [Disabled, Reject, Copy, Move].map(KittyDropStatus::operation),
        [0, 0, 1, 2]
    );
}

#[test]
fn terminal_settings_enforce_real_bounds_and_round_trip() {
    use super::{DEFAULT_HISTORY_LINES, TerminalSettings};
    assert_eq!(
        TerminalSettings::default().history_lines,
        DEFAULT_HISTORY_LINES
    );
    for (lines, valid) in [(0, false), (1, true), (1_000_000, true), (1_000_001, false)] {
        let settings = TerminalSettings {
            history_lines: lines,
            ..Default::default()
        };
        assert_eq!(settings.validate().is_ok(), valid);
        let encoded = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<TerminalSettings>(&encoded).unwrap(),
            settings
        );
    }
    for (word_separators, valid) in [
        ("".into(), false),
        ("日".repeat(256), true),
        ("日".repeat(257), false),
        ("a\0b".into(), false),
    ] {
        let settings = TerminalSettings {
            word_separators: Some(word_separators),
            ..Default::default()
        };
        assert_eq!(settings.validate().is_ok(), valid);
    }
}
