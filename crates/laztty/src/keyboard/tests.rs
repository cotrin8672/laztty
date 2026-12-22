use super::*;
use crate::config::{Action, KeyTableActivation, PrintableShortcut, Shortcut};
use crate::terminal_input::append_text;
use laztty_terminal_api::{Key, KeyAction, PhysicalKey};
use std::{ptr::null_mut, time::Instant};

fn native(keyboard: &mut Keyboard, message: u32, value: WPARAM, scan: u8, repeats: u16) {
    keyboard.push_native(
        NativeInput {
            message,
            wp: value,
            lp: ((scan as LPARAM) << 16) | repeats as LPARAM,
            physical_mods: KeyModifiers::default(),
        },
        Modifiers::default(),
        false,
    );
}

#[test]
fn standalone_surrogate_pair_is_delivered_before_a_following_physical_key() {
    let mut keyboard = Keyboard::default();
    native(&mut keyboard, WM_CHAR, 0xd83d, 0, 1);
    native(&mut keyboard, WM_CHAR, 0xde00, 0, 2);
    native(&mut keyboard, WM_KEYDOWN, WPARAM::from(VK_RETURN), 0x1c, 1);
    let Some(KeyboardEvent::Text(text, repeats, alt)) = keyboard.next(false) else {
        panic!("standalone text must precede the native key");
    };
    let mut output = String::new();
    append_text(&mut output, &text, repeats, alt);
    assert_eq!(output, "😀😀");
    assert!(keyboard.next(false).is_none());
}

#[test]
fn a_translated_character_uses_its_native_scan_and_repeat_count() {
    let mut keyboard = Keyboard::default();
    native(&mut keyboard, WM_KEYDOWN, WPARAM::from(b'A'), 0x1e, 1);
    native(&mut keyboard, WM_KEYDOWN, WPARAM::from(b'B'), 0x30, 1);
    native(&mut keyboard, WM_CHAR, WPARAM::from(b'a'), 0x1e, 3);

    let Some(Pending::Key(first)) = keyboard.pending.front() else {
        panic!("first physical key");
    };
    assert_eq!(first.units, [u16::from(b'a')]);
    assert_eq!(first.repeats, 3);
    let Some(Pending::Key(second)) = keyboard.pending.back() else {
        panic!("second physical key");
    };
    assert!(second.foreign_text);
    assert!(second.units.is_empty());
}

#[test]
fn system_f4_preserves_super_and_uses_the_native_alt_bit() {
    for alt in [false, true] {
        let mut keyboard = Keyboard::default();
        keyboard.push_native(
            NativeInput {
                message: WM_SYSKEYDOWN,
                wp: WPARAM::from(VK_F4),
                lp: (LPARAM::from(alt) << 29) | 0x003e0002,
                physical_mods: KeyModifiers {
                    super_key: true,
                    ..Default::default()
                },
            },
            Modifiers::default(),
            false,
        );
        let Some(KeyboardEvent::SystemF4(key)) = keyboard.next(false) else {
            panic!("system F4 press");
        };
        assert_eq!(key.repeats, 2);
        let modifiers = KeyModifiers {
            alt,
            super_key: true,
            ..Default::default()
        };
        assert_eq!(key.shortcut_modifiers(), modifiers);
        assert_eq!(key.physical(false).modifiers, modifiers);
        assert_eq!(key.physical(false).key, PhysicalKey::F4);
        assert!(matches!(key.legacy_key(false), Some(Key::Function(4))));
    }
}

#[test]
fn a_remapped_interrupt_reports_ctrl_c_and_keeps_its_meaning_while_held() {
    let mut keyboard = Keyboard::default();
    keyboard.push_native(
        NativeInput {
            message: WM_SYSKEYDOWN,
            wp: WPARAM::from(VK_F4),
            lp: (1 << 29) | 0x003e0001,
            physical_mods: KeyModifiers {
                caps_lock: true,
                ..Default::default()
            },
        },
        Modifiers::default(),
        false,
    );
    let Some(KeyboardEvent::SystemF4(key)) = keyboard.next(false) else {
        panic!("system F4 press");
    };
    assert!(key.remaps_interrupt());
    let physical = key.physical(true);
    assert_eq!(physical.key, PhysicalKey::C);
    assert_eq!(physical.action, KeyAction::Press);
    assert_eq!(
        physical.modifiers,
        KeyModifiers {
            ctrl: true,
            caps_lock: true,
            ..Default::default()
        }
    );
    assert_eq!(physical.text, None);

    keyboard.remember_interrupt(&key, 7, physical);
    let held = keyboard.held(&key).expect("held interrupt");
    assert!(held.interrupt());
    assert_eq!(held.pane, 7);
    keyboard.remember(&key, 8, key.physical(false), true);
    assert!(!keyboard.held(&key).expect("held key").interrupt());
}

#[test]
fn an_ime_commit_remains_addressed_to_the_original_pane() {
    let mut keyboard = Keyboard::default();
    keyboard.push_ime(Ime::Enabled, null_mut(), Some(3));
    keyboard.push_ime(Ime::Commit("日本語".into()), null_mut(), Some(4));
    let Some(KeyboardEvent::ImeCommit(pane, text)) = keyboard.next(false) else {
        panic!("IME commit");
    };
    assert_eq!(pane, Some(3));
    assert_eq!(text, "日本語");
}

#[test]
fn leader_ime_gate_bypasses_only_active_main_window_keydowns() {
    let gate = LeaderImeGate::default();
    let hwnd = std::ptr::without_provenance_mut(0x1234);
    let other = std::ptr::without_provenance_mut(0x5678);
    let now = Instant::now();
    let active = Some(now + std::time::Duration::from_secs(1));

    assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));
    gate.bind(hwnd);
    gate.sync(active, false);

    assert!(gate.should_bypass(hwnd, WM_KEYDOWN, now));
    assert!(gate.should_bypass(hwnd, WM_SYSKEYDOWN, now));
    assert!(!gate.should_bypass(hwnd, WM_CHAR, now));
    assert!(!gate.should_bypass(other, WM_KEYDOWN, now));

    gate.sync(active, true);
    assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));

    gate.sync(Some(now), false);
    assert!(!gate.should_bypass(hwnd, WM_KEYDOWN, now));

    assert!(!gate.take_skipped(0x1e));
    gate.mark_skipped(0x1e);
    assert!(gate.take_skipped(0x1e));
    assert!(!gate.take_skipped(0x1e));
    gate.mark_skipped(0x1e);
    gate.mark_skipped(0x1e);
    assert!(gate.take_skipped(0x1e));
    assert!(gate.take_skipped(0x1e));
    assert!(!gate.take_skipped(0x1e));
    gate.mark_skipped(0x1d);
    assert!(!gate.take_skipped(0x1e));
    assert!(gate.take_skipped(0x1d));
}

#[test]
fn skipped_translation_never_waits_for_late_wm_char() {
    assert!(should_wait_for_text(
        0x24,
        true,
        Modifiers::default(),
        false,
        false,
        false
    ));
    assert!(!should_wait_for_text(
        0x24,
        true,
        Modifiers::default(),
        false,
        false,
        true
    ));
}

#[test]
fn cancel_composition_clears_active_preedit_and_pane() {
    let mut keyboard = Keyboard::default();
    keyboard.push_ime(Ime::Enabled, null_mut(), Some(2));
    keyboard.push_ime(Ime::Preedit("ｊ".into(), Some((0, 1))), null_mut(), Some(2));
    assert!(keyboard.composing);
    assert!(keyboard.preedit.is_some());
    assert_eq!(keyboard.composition_pane, Some(2));

    keyboard.cancel_composition(null_mut());
    assert!(!keyboard.composing);
    assert!(keyboard.preedit.is_none());
    assert_eq!(keyboard.composition_pane, None);
}

#[test]
fn leader_reports_repaint_transitions_and_expires_at_its_deadline() {
    let config = crate::config::evaluate(
        std::path::Path::new("leader.lua"),
        r#"local laztty = require 'laztty'
            laztty.g.mapleader='<C-q>'
            laztty.keymap.set('n','<leader>x', laztty.action.send_string('used'))
            return {}"#,
    )
    .unwrap();
    let keys = config.keymap;
    let mut state = ShortcutState::new(keys);
    let start = Instant::now();
    let timeout = std::time::Duration::from_millis(1000);
    let ctrl = KeyModifiers {
        ctrl: true,
        ..KeyModifiers::default()
    };
    let plain = KeyModifiers::default();
    let prefix = u16::from(b'Q');
    let just_before = start + timeout - std::time::Duration::from_millis(1);
    let end = start + timeout;

    let (shortcut, repaint) = state.resolve(prefix, ctrl, false, false, start, None);
    assert!(matches!(shortcut, Shortcut::Leader));
    assert!(repaint);
    assert_eq!(state.leader_deadline, Some(end));
    assert!(matches!(
        state.resolve(VK_SHIFT, plain, false, false, just_before, None),
        (Shortcut::Consumed, false)
    ));
    assert!(matches!(
        state.resolve(prefix, ctrl, true, false, just_before, None),
        (Shortcut::Consumed, false)
    ));
    assert!(state.leader_is_active(just_before));
    assert!(!state.expire_leader(just_before));
    assert!(state.expire_leader(end));
    assert!(!state.expire_leader(end));
    assert_eq!(state.leader_deadline, None);

    for (key, bound) in [(b'X', true), (b'Z', false)] {
        assert!(matches!(
            state.resolve(prefix, ctrl, false, false, end, None),
            (Shortcut::Leader, true)
        ));
        let (shortcut, repaint) = state.resolve(u16::from(key), plain, false, false, end, None);
        assert!(matches!(
            (shortcut, bound),
            (Shortcut::Action(Action::SendString(_)), true) | (Shortcut::Pass, false)
        ));
        assert!(repaint);
        assert!(!state.leader_is_active(end));
        assert_eq!(state.leader_deadline, None);
    }
}

#[test]
fn one_shot_webview_capture_expires_without_a_queued_action() {
    let config = crate::config::evaluate(
        std::path::Path::new("one-shot.lua"),
        r#"local laztty = require 'laztty'
            laztty.keymap.set('once','z','z')
            laztty.keymap.set('n','<F8>g','g')
            return {}"#,
    )
    .unwrap();
    let keys = config.keymap;
    let chord = PrintableShortcut {
        vk: u16::from(b'Z'),
        shift: false,
        super_key: false,
    };
    for (vk, repeated) in [(VK_F9, false), (VK_F8, true)] {
        let mut state = ShortcutState::new(keys.clone());
        state.key_tables.push(KeyTableActivation {
            name: "once".into(),
            one_shot: true,
        });
        assert!(state.printable_shortcuts().contains(&chord));
        let (outcome, capture) = state.resolve_webview(vk, KeyModifiers::default(), repeated);
        assert!(matches!(
            (outcome, repeated),
            (Shortcut::Pass, false) | (Shortcut::Consumed, true)
        ));
        assert!(!capture.expect("changed capture").contains(&chord));
        assert!(state.key_tables.is_empty());
    }
}

#[test]
fn key_functions_reach_the_terminal_but_not_a_focused_page() {
    let config = crate::config::evaluate(
        std::path::Path::new("functions.lua"),
        r#"local laztty = require 'laztty'
            laztty.g.mapleader='<F8>'
            laztty.keymap.set('n','h', function() end)
            laztty.keymap.set('n','<leader>h', function() end)
            return {}"#,
    )
    .unwrap();
    let keys = config.keymap;
    let mut state = ShortcutState::new(keys);
    let h = u16::from(b'H');
    let none = KeyModifiers::default();
    assert!(matches!(
        state.resolve(h, none, false, false, Instant::now(), None).0,
        Shortcut::Action(Action::KeyCallback(_))
    ));
    assert!(!state.printable_shortcuts().iter().any(|key| key.vk == h));
    assert!(matches!(
        state.resolve_webview(h, none, false).0,
        Shortcut::Pass
    ));
    assert!(matches!(
        state.resolve_webview(VK_F8, none, false).0,
        Shortcut::Leader
    ));
    assert!(matches!(
        state.resolve_webview(h, none, false).0,
        Shortcut::Consumed
    ));
    assert_eq!(state.leader_deadline, None);
}

#[test]
fn prepare_shortcut_step_tracks_leader_cancel_and_lua_origin() {
    let config = crate::config::evaluate(
        std::path::Path::new("prepare-step.lua"),
        r#"local laztty = require 'laztty'
            laztty.g.mapleader='<F8>'
            laztty.keymap.set('n','h', function() end)
            laztty.keymap.set('n','<leader>q','q')
            laztty.keymap.set('n','j', laztty.action.copy_or_interrupt())
            laztty.keymap.set('n','m', laztty.action.send_string('direct'))
            return {}"#,
    )
    .unwrap();
    let keys = config.keymap;
    let mut state = ShortcutState::new(keys);
    let none = KeyModifiers::default();
    let now = Instant::now();

    let webview_leader = prepare_shortcut_step(&mut state, VK_F8, none, false, true, now, |_| {
        Shortcut::Pass
    });
    assert!(webview_leader.leader_changed);
    assert!(!webview_leader.cancel_composition);
    state.expire_leader(now + std::time::Duration::from_secs(10));

    let leader = prepare_shortcut_step(&mut state, VK_F8, none, false, false, now, |_| {
        Shortcut::Pass
    });
    assert!(leader.leader_changed);
    assert!(leader.cancel_composition);
    assert!(matches!(
        leader.decision,
        ShortcutDecision::Route(KeyRoute::Consumed)
    ));

    state.expire_leader(now + std::time::Duration::from_secs(10));
    let from_callback =
        prepare_shortcut_step(&mut state, u16::from(b'H'), none, false, false, now, |_| {
            Shortcut::Action(Action::SendString("ok".into()))
        });
    assert!(matches!(
        from_callback.decision,
        ShortcutDecision::Action {
            action: Action::SendString(_),
            from_lua: true
        }
    ));

    let direct =
        prepare_shortcut_step(&mut state, u16::from(b'M'), none, false, false, now, |_| {
            Shortcut::Pass
        });
    assert!(matches!(
        direct.decision,
        ShortcutDecision::Action {
            action: Action::SendString(_),
            from_lua: false
        }
    ));

    let copy_int =
        prepare_shortcut_step(&mut state, u16::from(b'J'), none, false, false, now, |_| {
            Shortcut::Pass
        });
    assert!(matches!(
        copy_int.decision,
        ShortcutDecision::CopyOrInterrupt
    ));

    let pass = prepare_shortcut_step(&mut state, u16::from(b'K'), none, false, false, now, |_| {
        Shortcut::Pass
    });
    assert!(matches!(
        pass.decision,
        ShortcutDecision::Route(KeyRoute::Forward)
    ));
}

#[test]
fn ambiguous_prefix_times_out_to_shorter_binding_and_mismatch_replays_before_new_key() {
    let cfg = crate::config::evaluate(
        std::path::Path::new("sequences.lua"),
        r#"
        local l=require'laztty'; local s=l.keymap.set
        l.o.timeoutlen=30
        s('n','a','one'); s('n','abc','three'); s('n','x','other'); s('n','jk','only')
        return {}"#,
    )
    .unwrap();
    let plain = KeyModifiers::default();
    let start = Instant::now();
    let end = start + std::time::Duration::from_millis(30);
    let mut map = ShortcutState::new(cfg.keymap);
    let press =
        |m: &mut ShortcutState, c: u8| m.resolve(c.into(), plain, false, false, start, None).0;
    assert!(matches!(press(&mut map, b'A'), Shortcut::Leader));
    assert!(map.expire_leader(end));
    assert!(matches!(&map.deferred[0].exact,Some((1, Action::SendString(s))) if s=="one"));
    map.deferred.clear();
    for c in b"AB" {
        assert!(matches!(press(&mut map, *c), Shortcut::Leader));
    }
    assert!(matches!(press(&mut map,b'C'),Shortcut::Action(Action::SendString(s)) if s=="three"));
    assert!(map.deferred.is_empty());
    assert!(matches!(press(&mut map, b'J'), Shortcut::Leader));
    assert!(matches!(press(&mut map,b'X'),Shortcut::Action(Action::SendString(s)) if s=="other"));
    assert!(map.deferred.len() == 1 && map.deferred[0].exact.is_none());
}

#[test]
fn timed_out_or_mismatched_native_prefix_keeps_press_and_release() {
    let cfg = crate::config::evaluate(
        std::path::Path::new("native.lua"),
        "local l=require'laztty'; l.keymap.set('n','<S-F4>x','done'); return {}",
    )
    .unwrap();
    let start = Instant::now();
    let mods = KeyModifiers {
        shift: true,
        caps_lock: true,
        ..Default::default()
    };
    for timeout in [false, true] {
        let mut keys = Keyboard::default();
        keys.push_native(
            NativeInput {
                message: WM_SYSKEYDOWN,
                wp: VK_F4.into(),
                lp: 0x003e0002,
                physical_mods: mods,
            },
            Modifiers {
                shift: true,
                ..Default::default()
            },
            false,
        );
        let Some(KeyboardEvent::SystemF4(key)) = keys.next(false) else {
            panic!("physical press")
        };
        let mut state = ShortcutState::new(cfg.keymap.clone());
        assert!(matches!(
            state
                .resolve(
                    key.vk,
                    key.shortcut_modifiers(),
                    false,
                    false,
                    start,
                    Some((17, &key))
                )
                .0,
            Shortcut::Leader
        ));
        assert!(state.record_release(key.identity(), mods));
        if timeout {
            assert!(state.expire_leader(start + std::time::Duration::from_secs(2)));
        } else {
            assert!(matches!(
                state
                    .resolve(b'Z'.into(), Default::default(), false, false, start, None)
                    .0,
                Shortcut::Pass
            ));
        }
        let batch = state.deferred.pop().unwrap();
        assert!(batch.exact.is_none());
        let mut events = batch.remaining(0);
        let Some(SavedEvent::Press(17, replayed)) = events.next() else {
            panic!("no replayed press")
        };
        assert_eq!(replayed.repeats, 2);
        assert_eq!(replayed.physical(false).modifiers, mods);
        assert_eq!(replayed.physical(false).key, PhysicalKey::F4);
        assert!(matches!(replayed.legacy_key(false), Some(Key::Function(4))));
        assert!(
            matches!(events.next(),Some(SavedEvent::Release(id,m)) if id==key.identity() && m==mods)
        );
        assert!(events.next().is_none());
    }
}

#[test]
fn focused_page_keeps_editing_keys_and_never_queues_a_terminal_action() {
    let cfg = crate::config::evaluate(
        std::path::Path::new("page.lua"),
        r#"
        local l=require 'laztty'; local set=l.keymap.set
        set('n','jk','mapped'); set('n','JZ','shifted'); set('n','<Tab>x','tab');
        set('n','gg','long'); set('n','g','direct');
        set('n','hh','long'); set('n','h',function() end);
        set('n','<F8>r','resize'); set('n','<F8>rx','longer'); return {}"#,
    )
    .unwrap();
    let mut state = ShortcutState::new(cfg.keymap);
    let none = KeyModifiers::default();
    let capture = state.printable_shortcuts();
    for (vk, mods) in [
        (u16::from(b'J'), none),
        (
            u16::from(b'J'),
            KeyModifiers {
                shift: true,
                ..none
            },
        ),
        (VK_TAB, none),
        (u16::from(b'H'), none),
    ] {
        assert!(!capture.iter().any(|c| c.vk == vk && c.shift == mods.shift));
        assert!(matches!(
            state.resolve_webview(vk, mods, false).0,
            Shortcut::Pass
        ));
        assert!(state.leader_deadline.is_none());
    }
    assert!(capture.iter().any(|c| c.vk == u16::from(b'G')));
    assert!(matches!(state.resolve_webview(b'G'.into(),none,false).0,
        Shortcut::Action(Action::SendString(s)) if s=="direct"));
    assert!(matches!(
        state.resolve_webview(VK_F8, none, false).0,
        Shortcut::Leader
    ));
    assert!(matches!(state.resolve_webview(b'R'.into(),none,false).0,
        Shortcut::Action(Action::SendString(s)) if s=="resize"));
    assert!(state.leader_deadline.is_none() && state.deferred.is_empty());
    // The same unmodified jk mapping still runs in the terminal.
    let now = Instant::now();
    assert!(matches!(
        state.resolve(b'J'.into(), none, false, false, now, None).0,
        Shortcut::Leader
    ));
    assert!(
        matches!(state.resolve(b'K'.into(),none,false,false,now,None).0,
        Shortcut::Action(Action::SendString(s)) if s=="mapped")
    );
}

#[test]
fn skipped_translation_only_applies_to_physical_keydowns() {
    use rune_window::{
        event::KeyEvent,
        keyboard::{Key as RuneKey, KeyCode, PhysicalKey as RunePhysicalKey},
    };

    let event = |physical, state| KeyEvent {
        physical_key: physical,
        logical_key: RuneKey::Unidentified(rune_window::keyboard::NativeKey::Unidentified),
        text: None,
        location: rune_window::keyboard::KeyLocation::Standard,
        state,
        repeat: false,
        text_with_all_modifiers: None,
        key_without_modifiers: RuneKey::Unidentified(
            rune_window::keyboard::NativeKey::Unidentified,
        ),
    };
    assert!(takes_skipped_translation(&event(
        RunePhysicalKey::Code(KeyCode::KeyA),
        ElementState::Pressed
    )));
    assert!(!takes_skipped_translation(&event(
        RunePhysicalKey::Code(KeyCode::KeyA),
        ElementState::Released
    )));
    assert!(!takes_skipped_translation(&event(
        RunePhysicalKey::Unidentified(rune_window::keyboard::NativeKeyCode::Unidentified),
        ElementState::Pressed
    )));

    use rune_window::platform::scancode::PhysicalKeyExtScancode;
    let gate = LeaderImeGate::default();
    let scan = RunePhysicalKey::Code(KeyCode::KeyA)
        .to_scancode()
        .expect("KeyA scancode");
    gate.mark_skipped(scan);
    let released = event(RunePhysicalKey::Code(KeyCode::KeyA), ElementState::Released);
    let bare_char = event(
        RunePhysicalKey::Unidentified(rune_window::keyboard::NativeKeyCode::Unidentified),
        ElementState::Pressed,
    );
    let pressed = event(RunePhysicalKey::Code(KeyCode::KeyA), ElementState::Pressed);
    let take = |event| take_skipped_translation(&gate, event);
    assert!(!take(&released));
    assert!(!take(&bare_char));
    assert!(gate.skipped_pending());
    assert!(take(&pressed));
    assert!(!gate.skipped_pending());
    gate.mark_skipped(scan);
    gate.mark_skipped(scan);
    let mut repeated = pressed.clone();
    repeated.repeat = true;
    assert!(take(&pressed));
    assert!(take(&repeated));
    assert!(!gate.skipped_pending());
    // An AltGr pseudo-Ctrl marker must not apply to the following real key,
    // and a later real key must consume out of order without dropping the pseudo marker.
    gate.mark_skipped(0x1d);
    assert!(!take(&pressed));
    assert!(gate.skipped_pending());
    gate.mark_skipped(scan);
    assert!(take(&pressed));
    assert!(gate.take_skipped(0x1d));
}

#[test]
fn marker_uses_only_scans_rune_can_deliver_as_physical_presses() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_PACKET, VK_RIGHT};
    // Extended arrow and the same non-extended scan on the numpad are distinct.
    assert_eq!(message_scancode(VK_RIGHT, 0x014d_0001), Some(0xe04d));
    assert_eq!(message_scancode(VK_RIGHT, 0x004d_0001), Some(0x4d));
    assert_eq!(message_scancode(VK_PACKET, 0x001e_0001), None);
    assert_eq!(message_scancode(0, 0), None);
}
