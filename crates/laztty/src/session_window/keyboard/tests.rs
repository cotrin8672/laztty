use super::*;
use std::{ffi::OsString, os::windows::ffi::OsStringExt};

#[test]
fn close_requires_a_target_and_respects_confirmation_and_scope() {
    let unexpected = |_: &str| -> Result<bool> { panic!("unexpected confirmation") };
    assert!(
        close_command(None, true, true, unexpected)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        close_command(Some(7), false, false, unexpected).unwrap(),
        Some(Command::ClosePane(7))
    ));
    for approved in [false, true] {
        let result = close_command(Some(9), true, true, |label| {
            assert!(label.contains("tab"));
            Ok(approved)
        })
        .unwrap();
        assert_eq!(result.is_some(), approved);
        if let Some(command) = result {
            assert!(matches!(command, Command::CloseTab { pane: 9 }));
        }
    }
}

#[test]
fn opening_a_tab_keeps_argument_boundaries_and_rejects_lossy_directories() {
    let launch = |cwd| {
        tab_command(crate::config::LaunchCommand {
            label: None,
            args: vec!["pwsh".into(), "two words".into()],
            cwd,
        })
    };
    assert!(matches!(launch(None), Ok(Command::Open { cwd: None, .. })));
    let path = r"C:\利用者\my project";
    assert!(
        matches!(launch(Some(path.into())), Ok(Command::Open { split: None, argv, cwd: Some(cwd) }) if cwd == path && argv == ["pwsh", "two words"])
    );
    assert!(launch(Some(OsString::from_wide(&[0xd800]).into())).is_err());
}

#[test]
fn skip_marker_consumption_keeps_webview_and_synthetic_rules() {
    use rune_window::{
        event::{ElementState, KeyEvent},
        keyboard::{Key, KeyCode, KeyLocation, NativeKey, NativeKeyCode, PhysicalKey},
        platform::scancode::PhysicalKeyExtScancode,
    };
    let gate = crate::keyboard::LeaderImeGate::default();
    let event = || KeyEvent {
        physical_key: PhysicalKey::Code(KeyCode::KeyA),
        logical_key: Key::Unidentified(NativeKey::Unidentified),
        text: None,
        location: KeyLocation::Standard,
        state: ElementState::Pressed,
        repeat: false,
        text_with_all_modifiers: None,
        key_without_modifiers: Key::Unidentified(NativeKey::Unidentified),
    };
    let scan = PhysicalKey::Code(KeyCode::KeyA).to_scancode().unwrap();
    gate.mark_skipped(scan);
    // Synthetic events must leave the marker for the real Rune event.
    assert_eq!(
        super::consume_skip_marker(&gate, &event(), true, false),
        None
    );
    assert!(gate.skipped_pending());
    // A focused WebView drops the key event but still consumes the marker before
    // the focus filter, preventing a stale marker after focus returns.
    assert_eq!(
        super::consume_skip_marker(&gate, &event(), false, true),
        None
    );
    assert!(!gate.skipped_pending());
    assert_eq!(
        super::consume_skip_marker(&gate, &event(), false, false),
        Some(false),
        "an empty queue must not mark an ordinary key press as skipped"
    );
    gate.mark_skipped(scan);
    assert_eq!(
        super::consume_skip_marker(&gate, &event(), false, false),
        Some(true)
    );
    assert_eq!(
        super::consume_skip_marker(&gate, &event(), false, false),
        Some(false),
        "a consumed marker must not affect the next key press"
    );
    assert!(!gate.skipped_pending());
    let mut released = event();
    released.state = ElementState::Released;
    gate.mark_skipped(scan);
    assert_eq!(
        super::consume_skip_marker(&gate, &released, false, false),
        Some(false)
    );
    assert!(gate.skipped_pending());
    let _ = NativeKeyCode::Unidentified;
}
