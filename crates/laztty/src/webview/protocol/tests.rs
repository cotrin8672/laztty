use super::shortcuts::{SHORTCUT_KEY_KIND, epoch_millis};
use super::*;
use crate::config::{PrintableShortcut, Shortcut};
use std::sync::Arc;
#[test]
fn printable_shortcuts_require_the_controller_nonce_and_current_capture() {
    let calls = Rc::new(Cell::new(0));
    let observer = Rc::clone(&calls);
    let inbox = Inbox {
        next: Cell::default(),
        focus_events: RefCell::default(),
        shortcuts: RefCell::new(Some(Rc::new(move |_, modifiers, _| {
            assert!(modifiers.shift && modifiers.super_key);
            observer.set(observer.get() + 1);
            (Shortcut::Consumed, None)
        }))),
        shortcut_actions: RefCell::default(),
        shortcut_nonce: "this-controller".into(),
        keyboard_frames: KeyboardFrames::default(),
        input_focus: Cell::new(super::super::InputFocus {
            owned: true,
            native: true,
            generation: 1,
        }),
        shortcut_leader_until: Cell::default(),
        modal_shortcuts: RefCell::new(vec![PrintableShortcut {
            vk: u16::from(b'G'),
            shift: true,
            super_key: true,
        }]),
        wake: Arc::new(|| {}),
    };
    let frame = |nonce, vk: u8, leader_until: u64, input_lease: &str| {
        json!({
            "kind": SHORTCUT_KEY_KIND, "nonce": nonce, "vk": vk,
            "leaderUntil": leader_until, "shift": true, "superKey": true, "repeat": false,
            "inputLease": input_lease,
        })
    };
    let handle = |value: Value| handle_shortcut_json(&value.to_string(), None, &inbox);
    assert!(!handle(frame("other", b'G', 0, "1")));
    assert!(!handle(
        json!({ "kind": SHORTCUT_KEY_KIND, "value": "form text" })
    ));
    assert!(handle(frame("this-controller", b'U', 0, "1")));
    let mut without_super = frame("this-controller", b'G', 0, "1");
    without_super["superKey"] = false.into();
    assert!(handle(without_super));
    assert_eq!(calls.get(), 0);
    assert!(handle(frame("this-controller", b'G', 0, "1")));
    let deadline = epoch_millis() + 10_000;
    inbox.shortcut_leader_until.set(deadline);
    assert!(handle(frame("this-controller", b'U', deadline, "1")));
    assert_eq!(inbox.shortcut_leader_until.get(), 0);
    assert!(handle(frame("this-controller", b'U', deadline, "1")));
    assert_eq!(calls.get(), 2);

    inbox.update_input_focus(|focus| focus.owned = false);
    assert!(handle(frame("this-controller", b'G', 0, "1")));
    inbox.update_input_focus(|focus| focus.owned = true);
    assert!(handle(frame("this-controller", b'G', 0, "1")));
    assert_eq!(calls.get(), 2);
    assert!(handle(frame("this-controller", b'G', 0, "2")));
    assert_eq!(calls.get(), 3);
    let escaped = frame("this-controller", b'G', 0, "2")
        .to_string()
        .replace("laztty.", "laztty\\u002e");
    assert!(handle_shortcut_json(&escaped, None, &inbox));
    assert_eq!(calls.get(), 4);
    assert!(handle_shortcut_message(
        &frame("this-controller", b'G', 0, "2"),
        None,
        &inbox
    ));
    assert_eq!(calls.get(), 5);
}
