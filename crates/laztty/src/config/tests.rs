use super::*;
use laztty_terminal_api::KeyModifiers;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F6, VK_F7, VK_F8, VK_F9};

fn keymap(source: &str) -> KeyMap {
    let source = format!(
        "local l=require 'laztty'; local set=l.keymap.set; local del=l.keymap.del; {source}\nreturn {{}}"
    );
    evaluate(Path::new("keys.lua"), &source).unwrap().keymap
}

#[test]
fn direct_clipboard_bindings_remain_terminal_only() {
    let map = keymap(
        "set('n','<C-c>',l.action.copy_or_interrupt()); set('n','p',l.action.paste_from()); set('n','g','!')",
    );
    let plain = KeyModifiers::default();
    let ctrl = KeyModifiers {
        ctrl: true,
        ..plain
    };
    for (key, mods, capture) in [
        (b'C', ctrl, false),
        (b'P', plain, false),
        (b'G', plain, true),
    ] {
        assert_eq!(
            direct_over_webview(map.lookup(key.into(), mods).unwrap()),
            capture
        );
    }
    let captured = map.printable_shortcuts(&[]);
    assert!(captured.iter().any(|chord| chord.vk == u16::from(b'G')));
    assert!(!captured.iter().any(|chord| chord.vk == u16::from(b'P')));
}

#[test]
fn notation_canonicalizes_modifiers_and_expands_each_leader_at_definition_time() {
    let map = keymap(
        r#"l.g.mapleader='g'
        set('n','<M-x>','alt'); set('n','<A-x>','replaced')
        set('n','<D-x>','super'); set('n','<C-A-S-D-x>','all')
        set('n','<Leader><d-x>','first'); l.g.mapleader='h'
        set('n','<leader><D-x>','second')"#,
    );
    for (seq, s) in [
        (&[(88, 2)][..], "replaced"),
        (&[(88, 8)], "super"),
        (&[(88, 15)], "all"),
        (&[(71, 0), (88, 8)], "first"),
        (&[(72, 0), (88, 8)], "second"),
    ] {
        assert!(matches!(map.matching("n",seq).0,Some(Action::SendString(text)) if text==s));
    }
}

#[test]
fn maps_replace_delete_and_describe_per_mode_and_decode_rhs() {
    let map = keymap(
        r#"set({'','resize'},'<F8>','<CR><Esc><C-c>',{desc='send keys'})
        set('n','<f8>','new'); del('','<F8>')"#,
    );
    assert!(map.lookup(VK_F8, KeyModifiers::default()).is_none());
    assert!(
        matches!(map.table_lookup("resize",VK_F8,KeyModifiers::default()),Some(Action::SendString(s)) if s=="\r\x1b\x03")
    );
    let entries: Vec<_> = map
        .descriptions()
        .map(|(desc, mode, lhs, _)| (desc, mode, lhs))
        .collect();
    assert_eq!(entries, [("send keys", "resize", "<F8>")]);
}

#[test]
fn rhs_uses_literal_symbols_without_assuming_a_keyboard_layout() {
    let map = keymap("set('n','<S-1>','<S-a>!?<lt>あ<S-Tab><F1>')");
    assert!(
        matches!(map.matching("n", &[(0x31, 1)]).0, Some(Action::SendString(s)) if s == "A!?<あ\x1b[Z\x1bOP")
    );
}

#[test]
fn all_named_keys_and_modifiers_reach_their_virtual_key() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let mut names: Vec<(String, u16)> = [
        ("CR", VK_RETURN),
        ("eSc", VK_ESCAPE),
        ("BS", VK_BACK),
        ("Del", VK_DELETE),
        ("Tab", VK_TAB),
        ("Space", VK_SPACE),
        ("up", VK_UP),
        ("down", VK_DOWN),
        ("Left", VK_LEFT),
        ("Right", VK_RIGHT),
        ("Home", VK_HOME),
        ("End", VK_END),
        ("PageUp", VK_PRIOR),
        ("PageDown", VK_NEXT),
        ("Insert", VK_INSERT),
    ]
    .into_iter()
    .map(|(name, vk)| (name.to_owned(), vk))
    .collect();
    names.extend((1..=24).map(|n| (format!("F{n}"), VK_F1 + n - 1)));
    for (name, vk) in names {
        let map = keymap(&format!("set('n','<{name}>','ok')"));
        assert!(
            matches!(map.lookup(vk,KeyModifiers::default()),Some(Action::SendString(s)) if s=="ok"),
            "{name}"
        );
    }
    for (notation, mask) in [("c", 4), ("s", 1), ("A", 2), ("M", 2), ("d", 8)] {
        let map = keymap(&format!("set('n','<{notation}-x>','ok')"));
        assert!(
            matches!(map.matching("n",&[(88,mask)]).0,Some(Action::SendString(s)) if s=="ok"),
            "{notation}"
        );
    }
    let map = keymap(
        r#"set('n','<F1>','<lt><Bslash><Bar>'); set('n','<F2>',l.action.send_string('<CR>'))"#,
    );
    assert!(
        matches!(map.lookup(VK_F1,Default::default()),Some(Action::SendString(s)) if s=="<\\|")
    );
    assert!(
        matches!(map.lookup(VK_F2,Default::default()),Some(Action::SendString(s)) if s=="<CR>")
    );
}

#[test]
fn invalid_key_notation_and_removed_config_spellings_are_rejected() {
    let path = Path::new("reject.lua");
    for key in [
        "<Ctrl-x>",
        "<Control-x>",
        "<Alt-x>",
        "<Shift-x>",
        "<Super-x>",
        "<Win-x>",
        "<Windows-x>",
        "<UpArrow>",
        "<Return>",
        "<Hyper-x>",
        "<F25>",
        "<C-C-x>",
    ] {
        assert!(
            evaluate(
                path,
                &format!("require('laztty').keymap.set('n','{key}','x');return {{}}")
            )
            .is_err(),
            "{key}"
        );
    }
    for mode in ["i", "v", "x", "s", "o", "t", "c"] {
        assert!(
            evaluate(
                path,
                &format!("require('laztty').keymap.set('{mode}','a','x');return {{}}")
            )
            .is_err(),
            "{mode}"
        );
    }
    for setup in [
        "s('n','<CR>','x',{table='n'})",
        "s('n','a','x',false)",
        "s('n','a','x');s('n','a','y',{unique=true})",
        "l.o.timeoutlen=-1",
        "l.keymap.del('n','b')",
        "s('n','a',l.action.SpawnTab)",
    ] {
        assert!(
            evaluate(
                path,
                &format!("local l=require'laztty'; local s=l.keymap.set; {setup};return {{}}")
            )
            .is_err(),
            "{setup}"
        );
    }
    for attr in [
        "keys={}",
        "key_tables={}",
        "leader={}",
        "window_decorations='FULL'",
    ] {
        assert!(
            evaluate(path, &format!("return {{{attr}}}")).is_err(),
            "{attr}"
        );
    }
}

#[test]
fn shortcuts_are_opt_in() {
    let map = Config::default().keymap;
    assert!(map.bindings().next().is_none());
    assert_eq!(map.timeout, keymap("").timeout);
    let guide = include_str!("../../../../guide/docs/config/keys.md");
    let source = guide
        .split_once("```lua")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let cfg = evaluate(Path::new("keys.lua"), source).unwrap();
    let map = cfg.keymap;
    assert_eq!(map.bindings().count(), 3);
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
            l.keymap.set('n','<F6>', l.action.spawn_ssh_in_new_tab { host = 'tab-host' })
            l.keymap.set('n','<F7>', l.action.spawn_ssh_in_new_window { host = 'window-host' })
            return {}"#,
    )
    .unwrap();
    let keys = cfg.keymap;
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
fn removed_show_status_line_is_an_unknown_setting() {
    for value in ["true", "false"] {
        let source = format!("return {{show_status_line={value}}}");
        let error = evaluate(Path::new("removed.lua"), &source)
            .err()
            .expect("removed setting must fail");
        assert!(format!("{error:#}").contains("unknown field `show_status_line`"));
    }
}

#[test]
fn background_settings_accept_inclusive_opacities_and_keep_validation_order() {
    let path = Path::new("opacity.lua");
    let absent = evaluate(path, "return {}").unwrap();
    assert_eq!(absent.window_background_opacity, None);
    assert_eq!(absent.backdrop_toggle_opacity, 0.7);
    for (window, toggle) in [(0., 1.), (1., 0.)] {
        let source = format!(
            "return {{ window_background_opacity = {window}, backdrop_toggle_opacity = {toggle} }}"
        );
        let cfg = evaluate(path, &source).unwrap();
        assert_eq!(cfg.window_background_opacity, Some(window));
        assert_eq!(cfg.backdrop_toggle_opacity, toggle);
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
        "return 7",
        "return { default_prog={} }",
        "return { color_output='force' }",
        "return { clipboard_read='always' }",
        "return { clipboard_read=true }",
        "local l=require 'laztty'; l.on('typo',function() end); return {}",
    ] {
        assert!(evaluate(Path::new("test.lua"), source).is_err(), "{source}");
    }
}

#[test]
fn invalid_keymap_actions_fail_at_the_action_not_the_config_shape() {
    for (rhs, reason) in [
        (
            "l.action.split_pane {direction='Sideways'}",
            "invalid pane direction",
        ),
        ("l.action.spawn_ssh_in_new_tab {host='-o'}", "SSH"),
        (
            "l.action.spawn_ssh_in_new_window {host='lab',args={}}",
            "args",
        ),
        ("{kind='BadAction'}", "BadAction"),
    ] {
        let source =
            format!("local l=require'laztty'; l.keymap.set('n','<F8>',{rhs}); return {{}}");
        let error = evaluate(Path::new("bad-action.lua"), &source)
            .err()
            .expect("rejected action");
        assert!(format!("{error:#}").contains(reason), "{rhs}: {error:#}");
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

#[test]
fn default_config_colors_are_the_built_in_colors() {
    use laztty_terminal_api::default_colors as d;
    let palette = Colors::default().palette().unwrap();
    assert_eq!(palette.foreground, Some(d::FOREGROUND));
    assert_eq!(palette.background, Some(d::BACKGROUND));
    assert_eq!(palette.ansi, d::ANSI.map(Some));
    assert_eq!(palette.cursor_fg, Some(d::CURSOR_TEXT));
    assert_eq!(palette.cursor_bg, Some(d::CURSOR));
    assert_eq!(palette.cursor_border, Some(d::CURSOR_BORDER));
    assert_eq!(palette.selection_fg, Some(d::SELECTION_FOREGROUND));
    assert_eq!(palette.selection_bg, Some(d::SELECTION_BACKGROUND));
    assert_eq!(palette.split, Some(d::SPLIT));
    assert_eq!(palette.compose_cursor, Some(d::COMPOSE_CURSOR));
    // Bright black differs from black so that dim text stays readable.
    assert_ne!(d::ANSI[0], d::ANSI[8]);
}
