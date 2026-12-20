use super::keymap::{HYPER, META};
use super::*;
use laztty_terminal_api::KeyModifiers;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F6, VK_F7, VK_F8, VK_F9};

#[test]
fn direct_clipboard_bindings_remain_terminal_only() {
    let keys = KeyMap::new(
        vec![
            Binding {
                key: "c".into(),
                mods: "Ctrl".into(),
                action: Action::CopyOrInterrupt,
            },
            Binding {
                key: "p".into(),
                mods: String::new(),
                action: Action::PasteFrom,
            },
            Binding {
                key: "g".into(),
                mods: String::new(),
                action: Action::SendString("!".into()),
            },
        ],
        None,
    )
    .unwrap();
    let ctrl = KeyModifiers {
        ctrl: true,
        ..KeyModifiers::default()
    };
    assert!(matches!(
        keys.lookup(u16::from(b'C'), ctrl),
        Some(Action::CopyOrInterrupt)
    ));
    assert!(keys.webview_lookup(u16::from(b'C'), ctrl).is_none());
    assert!(
        keys.webview_lookup(u16::from(b'P'), KeyModifiers::default())
            .is_none()
    );
    let captured = keys.printable_shortcuts(&[]);
    assert!(captured.iter().any(|chord| chord.vk == u16::from(b'G')));
    assert!(!captured.iter().any(|chord| chord.vk == u16::from(b'P')));
}

#[test]
fn shortcut_modifiers_remain_distinct_from_alt_and_leader() {
    let cfg = evaluate(
        Path::new("modifiers.lua"),
        r#"local laztty = require 'laztty'
            local opt, keymap, action = {}, laztty.keymap, laztty.action
            opt.leader = { key = 'g', mods = 'WIN|SHIFT' };
            keymap.set('x', action.SendString('plain'));
            keymap.set('<M-x>', action.SendString('alt'));
            keymap.set('<Meta-x>', action.SendString('meta'));
            keymap.set('<Hyper-x>', action.SendString('hyper'));
            keymap.set('<Win-x>', action.SendString('super'));
            keymap.set('<C-A-S-Super-x>', action.SendString('all'));
            keymap.set('<leader><Super-x>', action.SendString('leader-super'));
            return opt
            "#,
    )
    .unwrap();
    let keys = KeyMap::new(cfg.keys, cfg.leader).unwrap();
    let plain = KeyModifiers::default();
    let alt = KeyModifiers { alt: true, ..plain };
    let win = KeyModifiers {
        super_key: true,
        ..plain
    };
    let all = KeyModifiers {
        ctrl: true,
        alt: true,
        shift: true,
        ..win
    };
    let x = u16::from(b'X');
    for (mods, text) in [(plain, "plain"), (alt, "alt"), (win, "super"), (all, "all")] {
        let result = keys.lookup(x, mods);
        assert!(matches!(result, Some(Action::SendString(value)) if value == text));
        assert!(keys.webview_lookup(x, mods) == result);
    }
    for (mask, text) in [(META, "meta"), (HYPER, "hyper")] {
        assert!(
            matches!(keys.bindings.get(&(x, mask)), Some(Action::SendString(value)) if value == text)
        );
    }

    let prefix = u16::from(b'G');
    let shift_win = KeyModifiers { shift: true, ..win };
    assert!(keys.leader_timeout(prefix, win).is_none());
    assert!(keys.leader_timeout(prefix, shift_win).is_some());
    assert!(
        matches!(keys.with_leader(x, win), Some(Action::SendString(value)) if value == "leader-super")
    );
    assert!(keys.printable_shortcuts(&[]).contains(&PrintableShortcut {
        vk: prefix,
        shift: true,
        super_key: true,
    }));
}

#[test]
fn named_key_tables_preserve_removals_and_reject_leader_chords() {
    let binding = |mods: &str, action| Binding {
        key: "F8".to_owned(),
        mods: mods.to_owned(),
        action,
    };
    let bindings = || {
        vec![
            binding("", Action::ReloadConfiguration),
            binding("", Action::DisableDefaultAssignment),
        ]
    };
    let tables = HashMap::from([("resize".to_owned(), bindings())]);
    let map = KeyMap::new_with_tables(bindings(), None, tables).unwrap();
    assert!(map.lookup(VK_F8, KeyModifiers::default()).is_none());
    assert!(
        map.table_lookup("resize", VK_F8, KeyModifiers::default())
            .is_none()
    );
    let tables = HashMap::from([(
        "resize".to_owned(),
        vec![binding("LEADER", Action::DisableDefaultAssignment)],
    )]);
    let error = KeyMap::new_with_tables(Vec::new(), None, tables)
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "key table bindings cannot require LEADER"
    );
}

#[test]
fn shortcuts_are_opt_in() {
    let cfg = bundled().unwrap();
    let map = KeyMap::new_with_tables(cfg.keys, cfg.leader, cfg.key_tables).unwrap();
    assert!(map.bindings.is_empty() && map.tables.is_empty() && map.leader.is_none());
    let guide = include_str!("../../../../guide/docs/config/keys.md");
    let source = guide
        .split_once("```lua")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let cfg = evaluate(Path::new("keys.lua"), source).unwrap();
    let map = KeyMap::new(cfg.keys, cfg.leader).unwrap();
    assert_eq!(map.bindings.len(), 3);
    assert!(matches!(
        map.lookup(
            u16::from(b'T'),
            KeyModifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            }
        ),
        Some(Action::SpawnTab)
    ));
    assert!(matches!(
        map.lookup(VK_F8, KeyModifiers::default()),
        Some(Action::SplitPane(Direction::Right))
    ));
    assert!(matches!(
        map.lookup(VK_F9, KeyModifiers::default()),
        Some(Action::ReloadConfiguration)
    ));
}

#[test]
fn lua_errors_identify_the_profile_and_bound_execution() {
    let profile = Path::new("broken.lua");
    let error = evaluate(profile, "return {").err().unwrap();
    assert!(format!("{error:#}").contains("broken.lua"));
    let error = evaluate(profile, "while true do end").err().unwrap();
    assert!(format!("{error:#}").contains("timed out"));
}

#[test]
fn ssh_profile_actions_keep_the_host_alias_in_keymaps() {
    let cfg = evaluate(
        Path::new("ssh.lua"),
        r#"local l = require 'laztty'
            l.keymap.set('<F6>', l.action.SpawnSshInNewTab { host = 'tab-host' })
            l.keymap.set('<F7>', l.action.spawn_ssh_in_new_window { host = 'window-host' })
            return {}"#,
    )
    .unwrap();
    let keys = KeyMap::new(cfg.keys, cfg.leader).unwrap();
    assert!(matches!(
        keys.lookup(VK_F6, KeyModifiers::default()),
        Some(Action::SpawnSshInNewTab(launch)) if launch.host.as_str() == "tab-host"
    ));
    assert!(matches!(
        keys.lookup(VK_F7, KeyModifiers::default()),
        Some(Action::SpawnSshInNewWindow(launch)) if launch.host.as_str() == "window-host"
    ));
}

#[test]
fn clipboard_read_defaults_to_asking_and_accepts_explicit_policies() {
    let policy = |source| {
        evaluate(Path::new("test.lua"), source)
            .unwrap()
            .clipboard_read
    };
    assert_eq!(policy("return {}"), ClipboardReadPolicy::Ask);
    assert_eq!(
        policy("return {clipboard_read='allow'}"),
        ClipboardReadPolicy::Allow
    );
    assert_eq!(
        policy("return {clipboard_read='deny'}"),
        ClipboardReadPolicy::Deny
    );
}

#[test]
fn show_status_line_remains_accepted_for_lua_compatibility() {
    let path = Path::new("compat.lua");
    assert!(
        evaluate(path, "return { show_status_line = true }")
            .unwrap()
            .show_status_line
    );
    assert!(
        !evaluate(path, "return { show_status_line = false }")
            .unwrap()
            .show_status_line
    );
    assert!(evaluate(path, "return { show_status_line = 'yes' }").is_err());
}

#[test]
fn background_settings_accept_inclusive_opacities_and_keep_validation_order() {
    let path = Path::new("opacity.lua");
    let absent = evaluate(path, "return {}").unwrap();
    assert_eq!(absent.window_background_opacity, None);
    assert_eq!(absent.backdrop_toggle_opacity, None);
    for (window, toggle) in [(0., 1.), (1., 0.)] {
        let source = format!(
            "return {{ window_background_opacity = {window}, backdrop_toggle_opacity = {toggle} }}"
        );
        let cfg = evaluate(path, &source).unwrap();
        assert_eq!(cfg.window_background_opacity, Some(window));
        assert_eq!(cfg.backdrop_toggle_opacity, Some(toggle));
    }
    for field in ["window_background_opacity", "backdrop_toggle_opacity"] {
        for invalid in ["-0.1", "1.1", "0 / 0", "1 / 0", "-1 / 0"] {
            let source = format!("return {{ {field} = {invalid} }}");
            let error = evaluate(path, &source).err().expect("invalid opacity");
            assert_eq!(
                error.to_string(),
                format!("{field} must be between 0 and 1")
            );
        }
    }
    let error = evaluate(
        path,
        "return { window_background_opacity = 2, backdrop_toggle_opacity = 2 }",
    )
    .err()
    .expect("both opacities invalid");
    assert_eq!(
        error.to_string(),
        "window_background_opacity must be between 0 and 1"
    );
}

#[test]
fn rejects_malformed_settings_and_unsupported_actions() {
    for source in [
        "return { typo=true }",
        "return {font_size=-1}",
        "return {font_size=257}",
        "return {window_background_opacity=1.1}",
        "return {default_cursor_style='round'}",
        "return {cursor_blink_rate=0}",
        "return {colors={accent='#000000'}}",
        "return {keys={[2]={key='F8',action=require('laztty').action.SpawnTab}}}",
        "return {keys={{key='F25',action=require('laztty').action.SpawnTab}}}",
        "return {keys={{key='F8',mods='UNKNOWN',action=require('laztty').action.SpawnTab}}}",
        "return {keys={{key='F8',action=require('laztty').action.SplitPane{direction='Sideways'}}}}",
        "return {keys={{key='F8',action=require('laztty').action.SpawnSshInNewTab{host='-o'}}}}",
        "return {keys={{key='F8',action=require('laztty').action.SpawnSshInNewWindow{host='lab',args={}}}}}",
        "return 7",
        "return { default_prog={} }",
        "return { color_output='force' }",
        "return { clipboard_read='always' }",
        "return { clipboard_read=true }",
        "return {keys={{key='F1',action={kind='BadAction'}}}}",
        "local l=require 'laztty'; l.on('typo',function() end); return {}",
    ] {
        assert!(evaluate(Path::new("test.lua"), source).is_err(), "{source}");
    }
}

#[test]
fn direction_serde_preserves_wire_and_config_compatibility() {
    for (raw, expected) in [
        ("left", Direction::Left),
        ("Left", Direction::Left),
        ("right", Direction::Right),
        ("Right", Direction::Right),
        ("up", Direction::Above),
        ("Up", Direction::Above),
        ("above", Direction::Above),
        ("Above", Direction::Above),
        ("down", Direction::Below),
        ("Down", Direction::Below),
        ("below", Direction::Below),
        ("Below", Direction::Below),
    ] {
        let parsed: Direction = serde_json::from_str(&format!("\"{raw}\"")).unwrap();
        assert_eq!(parsed, expected, "{raw}");
    }
    assert!(serde_json::from_str::<Direction>("\"Sideways\"").is_err());

    assert_eq!(serde_json::to_string(&Direction::Left).unwrap(), "\"Left\"");
    assert_eq!(
        serde_json::to_string(&Direction::Right).unwrap(),
        "\"Right\""
    );
    assert_eq!(serde_json::to_string(&Direction::Above).unwrap(), "\"Up\"");
    assert_eq!(
        serde_json::to_string(&Direction::Below).unwrap(),
        "\"Down\""
    );
}
