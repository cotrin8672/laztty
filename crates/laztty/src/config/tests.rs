use super::*;
use laztty_terminal_api::KeyModifiers;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F6, VK_F7, VK_F8, VK_F9};

fn ts(body: &str) -> String {
    format!("import {{ action, config, keymap, on }} from \"laztty\";\n{body}\n")
}

fn keymap(body: &str) -> KeyMap {
    evaluate(Path::new("keys.ts"), &ts(body)).unwrap().keymap
}

#[test]
fn direct_clipboard_bindings_remain_terminal_only() {
    let map = keymap(
        r#"keymap.set("n","<C-c>",action.copyOrInterrupt());
        keymap.set("n","p",action.paste());
        keymap.set("n","g","!");"#,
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
        r#"keymap.leader = "g";
        keymap.set("n","<M-x>","alt"); keymap.set("n","<A-x>","replaced");
        keymap.set("n","<D-x>","super"); keymap.set("n","<C-A-S-D-x>","all");
        keymap.set("n","<Leader><d-x>","first"); keymap.leader = "h";
        keymap.set("n","<leader><D-x>","second");"#,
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
        r#"keymap.set(["","resize"],"<F8>","<CR><Esc><C-c>",{desc:"send keys"});
        keymap.set("n","<f8>","new"); keymap.del("","<F8>");"#,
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
    let map = keymap(r#"keymap.set("n","<S-1>","<S-a>!?<lt>あ<S-Tab><F1>");"#);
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
        let map = keymap(&format!(r#"keymap.set("n","<{name}>","ok");"#));
        assert!(
            matches!(map.lookup(vk,KeyModifiers::default()),Some(Action::SendString(s)) if s=="ok"),
            "{name}"
        );
    }
    for (notation, mask) in [("c", 4), ("s", 1), ("A", 2), ("M", 2), ("d", 8)] {
        let map = keymap(&format!(r#"keymap.set("n","<{notation}-x>","ok");"#));
        assert!(
            matches!(map.matching("n",&[(88,mask)]).0,Some(Action::SendString(s)) if s=="ok"),
            "{notation}"
        );
    }
    let map = keymap(
        r#"keymap.set("n","<F1>","<lt><Bslash><Bar>");
        keymap.set("n","<F2>",action.sendText("<CR>"));"#,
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
    let path = Path::new("reject.ts");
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
        "<F01>",
        "<F+1>",
        "<C-C-x>",
    ] {
        assert!(
            evaluate(path, &ts(&format!(r#"keymap.set("n","{key}","x");"#))).is_err(),
            "{key}"
        );
    }
    for mode in ["i", "v", "x", "s", "o", "t", "c"] {
        assert!(
            evaluate(path, &ts(&format!(r#"keymap.set("{mode}","a","x");"#))).is_err(),
            "{mode}"
        );
    }
    for setup in [
        r#"keymap.set("n","<CR>","x",{table:"n"});"#,
        r#"keymap.set("n","a","x",false);"#,
        r#"keymap.set("n","a","x"); keymap.set("n","a","y",{unique:true});"#,
        r#"keymap.set("n","a","x",{},1);"#,
        r#"keymap.del("n","a",1);"#,
        r#"keymap.list("n",1);"#,
        r#"on("commandFinished", ()=>{}, 1);"#,
        "keymap.timeout = -1;",
        r#"keymap.del("n","b");"#,
        r#"keymap.set("n","a",action.SpawnTab);"#,
    ] {
        assert!(evaluate(path, &ts(setup)).is_err(), "{setup}");
    }
    for attr in [
        "config({ keys: {} });",
        "config({ key_tables: {} });",
        "config({ leader: {} });",
        r#"config({ window_decorations: "FULL" });"#,
    ] {
        assert!(evaluate(path, &ts(attr)).is_err(), "{attr}");
    }
}

#[test]
fn shortcuts_are_opt_in() {
    let map = Config::default().keymap;
    assert!(map.bindings().next().is_none());
    assert_eq!(map.timeout, keymap("").timeout);
    let cfg = evaluate(
        Path::new("keys.ts"),
        &ts(r#"
keymap.set("n", "<C-S-t>", action.newTab());
keymap.set("n", "<F8>", action.splitPane("right"));
keymap.set("n", "<F9>", action.reloadConfig());
"#),
    )
    .unwrap();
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
fn typescript_errors_identify_the_profile_and_bound_execution() {
    let profile = Path::new("broken.ts");
    let error = evaluate(profile, "import { config } from \"laztty\";\nconfig({")
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("broken.ts"));
    let error = evaluate(profile, "while (true) {}").err().unwrap();
    assert!(format!("{error:#}").contains("timed out"));
}

#[test]
fn ssh_profile_actions_keep_the_host_alias_in_keymaps() {
    let cfg = evaluate(
        Path::new("ssh.ts"),
        &ts(r#"
keymap.set("n","<F6>", action.newTab({ ssh: "tab-host" }));
keymap.set("n","<F7>", action.newWindow({ ssh: "window-host" }));
"#),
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
    let policy = |source: &str| {
        evaluate(Path::new("test.ts"), &ts(source))
            .unwrap()
            .clipboard_read
    };
    assert_eq!(policy(""), ClipboardReadPolicy::Ask);
    assert_eq!(
        policy(r#"config({ clipboard: { read: "allow" } });"#),
        ClipboardReadPolicy::Allow
    );
    assert_eq!(
        policy(r#"config({ clipboard: { read: "deny" } });"#),
        ClipboardReadPolicy::Deny
    );
}

#[test]
fn removed_show_status_line_is_an_unknown_setting() {
    for value in ["true", "false"] {
        let source = ts(&format!("config({{ show_status_line: {value} }});"));
        let error = evaluate(Path::new("removed.ts"), &source)
            .err()
            .expect("removed setting must fail");
        assert!(format!("{error:#}").contains("unknown field `show_status_line`"));
    }
}

#[test]
fn background_settings_accept_inclusive_opacities_and_keep_validation_order() {
    let path = Path::new("opacity.ts");
    let absent = evaluate(path, &ts("")).unwrap();
    assert_eq!(absent.window_background_opacity, None);
    assert_eq!(absent.backdrop_toggle_opacity, 0.7);
    for (window, toggle) in [(0., 1.), (1., 0.)] {
        let source = ts(&format!(
            "config({{ window: {{ opacity: {window}, toggleOpacity: {toggle} }} }});"
        ));
        let cfg = evaluate(path, &source).unwrap();
        assert_eq!(cfg.window_background_opacity, Some(window));
        assert_eq!(cfg.backdrop_toggle_opacity, toggle);
    }
    for (field, key) in [
        ("window.opacity", "opacity"),
        ("window.toggleOpacity", "toggleOpacity"),
    ] {
        for invalid in ["-0.1", "1.1", "NaN", "Infinity", "-Infinity"] {
            let source = ts(&format!("config({{ window: {{ {key}: {invalid} }} }});"));
            let error = evaluate(path, &source).err().expect("invalid opacity");
            let message = error.to_string();
            assert!(
                message.contains(&format!("{field} must be between 0 and 1")),
                "{message}"
            );
            assert!(message.contains("opacity.ts:2:"), "{message}");
        }
    }
    let error = evaluate(
        path,
        &ts("config({ window: { opacity: 2, toggleOpacity: 2 } });"),
    )
    .err()
    .expect("both opacities invalid");
    let message = error.to_string();
    assert!(
        message.contains("window.opacity must be between 0 and 1"),
        "{message}"
    );
    assert!(
        !message.contains("window.toggleOpacity"),
        "first invalid field must be reported: {message}"
    );
}

#[test]
fn rejects_malformed_settings_and_unsupported_actions() {
    for source in [
        "config({ typo: true });",
        "config({ font: { size: -1 } });",
        "config({ font: { size: 257 } });",
        "config({ window: { opacity: 1.1 } });",
        "config({ cursor: { style: \"round\" } });",
        "config({ cursor: { blinkInterval: 0 } });",
        "config({ theme: { accent: \"#000000\" } });",
        "config(7);",
        "config({ shell: { program: [] } });",
        "config({ shell: { colorOutput: \"force\" } });",
        "config({ clipboard: { read: \"always\" } });",
        "config({ clipboard: { read: true } });",
        "on(\"typo\", () => {});",
    ] {
        assert!(
            evaluate(Path::new("test.ts"), &ts(source)).is_err(),
            "{source}"
        );
    }
}

#[test]
fn invalid_keymap_actions_fail_at_the_action_not_the_config_shape() {
    for (rhs, reason) in [
        (r#"action.splitPane("Sideways")"#, "invalid pane direction"),
        (r#"action.splitPane("Left")"#, "invalid pane direction"),
        (r#"action.focusPane("Up")"#, "invalid pane direction"),
        (r#"action.splitPane("above")"#, "invalid pane direction"),
        (r#"action.focusPane("below")"#, "invalid pane direction"),
        (r#"action.newTab({ ssh: "-o" })"#, "SSH"),
        (r#"action.newWindow({ ssh: "lab", args: [] })"#, "args"),
        ("{ kind: 'BadAction' }", "laztty action"),
    ] {
        let source = ts(&format!(r#"keymap.set("n","<F8>",{rhs});"#));
        let error = evaluate(Path::new("bad-action.ts"), &source)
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
fn nowait_bindings_list_and_filter_registered_mappings() {
    let map = keymap(
        r#"
keymap.set("n", "a", action.newTab(), { desc: "first", nowait: true });
keymap.set("n", "ab", action.showLauncher(), { desc: "longer" });
const all = keymap.list();
if (all.length !== 2) throw new Error("list length");
const short = all.find((entry) => entry.lhs === "a");
if (!short || short.mode !== "n" || short.desc !== "first" || short.nowait !== true) {
  throw new Error("binding fields");
}
const long = all.find((entry) => entry.lhs === "ab");
if (long.nowait !== undefined || long.desc !== "longer") {
  throw new Error("default fields");
}
if (keymap.list("resize").length !== 0) throw new Error("mode filter");
keymap.set("resize", "q", "x");
keymap.set(["n", "resize"], "z", "y");
if (keymap.list("resize").length !== 2) throw new Error("resize list");
if (keymap.list(["n"]).length !== 3) throw new Error("mode list");
keymap.del("resize", "q");
if (keymap.list("resize").length !== 1) throw new Error("deleted");
"#,
    );
    assert!(matches!(
        map.matching("n", &[(u16::from(b'A'), 0)]).0,
        Some(Action::SpawnTab)
    ));
    assert!(!map.matching("n", &[(u16::from(b'A'), 0)]).1);
}

fn strip_js_comments(source: &str) -> String {
    let mut out = String::new();
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut previous = '\0';
            for next in chars.by_ref() {
                if previous == '*' && next == '/' {
                    break;
                }
                if next == '\n' {
                    out.push('\n');
                }
                previous = next;
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn interface_body<'a>(source: &'a str, name: &str) -> &'a str {
    let needle = format!("export interface {name}");
    let start = source
        .find(&needle)
        .unwrap_or_else(|| panic!("missing interface {name}"))
        + needle.len();
    let open = start + source[start..].find('{').expect("interface body");
    let mut depth = 0usize;
    for (offset, ch) in source[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open + 1..open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated interface {name}")
}

fn skip_quoted(bytes: &[u8], index: &mut usize) {
    let quote = bytes[*index];
    *index += 1;
    while *index < bytes.len() {
        if bytes[*index] == b'\\' {
            *index += 2;
        } else if bytes[*index] == quote {
            *index += 1;
            return;
        } else {
            *index += 1;
        }
    }
}

fn interface_fields(body: &str) -> std::collections::BTreeSet<String> {
    let mut fields = std::collections::BTreeSet::new();
    let bytes = body.as_bytes();
    let mut index = 0;
    let mut parens = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if matches!(byte, b'"' | b'\'' | b'`') {
            skip_quoted(bytes, &mut index);
        } else if byte == b'(' {
            parens += 1;
            index += 1;
        } else if byte == b')' {
            parens = parens.saturating_sub(1);
            index += 1;
        } else if byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$') {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'$'))
            {
                index += 1;
            }
            let word = &body[start..index];
            let mut next = index;
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            if next < bytes.len() && bytes[next] == b'?' {
                next += 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
            }
            if parens == 0 && next < bytes.len() && bytes[next] == b':' {
                fields.insert(word.to_owned());
            }
        } else {
            index += 1;
        }
    }
    fields
}

fn interface_methods(body: &str) -> std::collections::BTreeSet<String> {
    let mut methods = std::collections::BTreeSet::new();
    let bytes = body.as_bytes();
    let mut index = 0;
    let mut depth = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if matches!(byte, b'"' | b'\'' | b'`') {
            skip_quoted(bytes, &mut index);
        } else if byte == b'{' {
            depth += 1;
            index += 1;
        } else if byte == b'}' {
            depth = depth.saturating_sub(1);
            index += 1;
        } else if depth == 0 && (byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')) {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'$'))
            {
                index += 1;
            }
            let word = &body[start..index];
            let mut next = index;
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            if next < bytes.len() && bytes[next] == b'(' {
                methods.insert(word.to_owned());
            }
        } else {
            index += 1;
        }
    }
    methods
}

fn names(values: &[&str]) -> std::collections::BTreeSet<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn declarations_match_implemented_actions_and_config_fields() {
    let declarations = strip_js_comments(include_str!("../../../../guide/docs/types/laztty.d.ts"));
    let actions = interface_methods(interface_body(&declarations, "Actions"));
    assert_eq!(
        actions,
        names(&[
            "showLauncher",
            "newTab",
            "newWindow",
            "splitPane",
            "focusPane",
            "resizePane",
            "resizeSidebar",
            "openSidebar",
            "closeSidebar",
            "toggleSidebar",
            "activateTabRelative",
            "activateTab",
            "closePane",
            "closeTab",
            "search",
            "clearScrollback",
            "scrollPrompts",
            "scrollPages",
            "scrollLines",
            "copyMode",
            "copy",
            "paste",
            "copyOrInterrupt",
            "sendText",
            "commandPalette",
            "activateKeyTable",
            "popKeyTable",
            "reloadConfig",
            "releaseWebviewFocus",
            "minimizeWindow",
            "toggleMaximizeWindow",
            "toggleFullScreen",
            "toggleBackdrop",
            "increaseFontSize",
            "decreaseFontSize",
            "resetFontSize",
            "setCursorColor",
        ])
    );
    let config = interface_fields(interface_body(&declarations, "Config"));
    assert_eq!(
        config,
        names(&[
            "openLink",
            "shell",
            "program",
            "env",
            "colorOutput",
            "launchMenu",
            "resume",
            "font",
            "family",
            "size",
            "zoomFactor",
            "syntheticBold",
            "ligatures",
            "window",
            "cols",
            "rows",
            "startMaximized",
            "motion",
            "decorations",
            "backdrop",
            "opacity",
            "toggleOpacity",
            "titleBar",
            "background",
            "surface",
            "accent",
            "theme",
            "light",
            "dark",
            "cursor",
            "style",
            "blink",
            "blinkInterval",
            "jumpTrail",
            "clipboard",
            "read",
            "write",
            "copyOnSelect",
            "mouse",
            "reportUnmodifiedAuxiliaryButtons",
            "wheelScrollLines",
            "images",
            "wordSeparators",
            "selection",
            "lines",
            "history",
            "allowLocalMedia",
            "storageMiB",
            "sidebar",
            "script",
            "timeLimit",
        ])
    );
    assert_eq!(
        interface_fields(interface_body(&declarations, "LinkClick")),
        names(&["url", "paneId", "path"])
    );
    assert_eq!(
        interface_fields(interface_body(&declarations, "Theme")),
        names(&[
            "name",
            "foreground",
            "background",
            "palette",
            "cursor",
            "cursorText",
            "cursorBorder",
            "selection",
            "split",
            "paneFocusGlow",
            "composeCursor",
            "extended",
        ])
    );
    assert_eq!(
        interface_fields(interface_body(&declarations, "Palette16")),
        names(&[
            "black",
            "red",
            "green",
            "yellow",
            "blue",
            "magenta",
            "cyan",
            "white",
            "brightBlack",
            "brightRed",
            "brightGreen",
            "brightYellow",
            "brightBlue",
            "brightMagenta",
            "brightCyan",
            "brightWhite",
        ])
    );
    assert_eq!(
        interface_fields(interface_body(&declarations, "Events")),
        names(&[
            "commandFinished",
            "exitCode",
            "pane",
            "userVarChanged",
            "name",
            "value",
            "tabsChanged",
            "tabs",
            "focusChanged",
            "focused",
        ])
    );
}

fn markdown_files(directory: &Path, output: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            markdown_files(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            output.push(path);
        }
    }
}

fn ts_blocks(markdown: &str) -> Vec<(bool, String)> {
    let mut blocks = Vec::new();
    let mut current: Option<(bool, String)> = None;
    for line in markdown.lines() {
        if let Some((_, block)) = &mut current {
            if line.trim() == "```" {
                let (tsx, block) = current.take().unwrap();
                blocks.push((tsx, block));
            } else {
                block.push_str(line);
                block.push('\n');
            }
        } else if line.trim() == "```ts" {
            current = Some((false, String::new()));
        } else if line.trim() == "```tsx" {
            current = Some((true, String::new()));
        }
    }
    blocks
}

fn block_filename(block: &str) -> Option<String> {
    let name = block.lines().next()?.strip_prefix("// ")?.trim();
    ((name.ends_with(".ts") || name.ends_with(".tsx")) && !name.contains('/'))
        .then(|| name.to_owned())
}

#[test]
fn guide_typescript_examples_evaluate() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guide/docs");
    let mut files = Vec::new();
    markdown_files(&docs, &mut files);
    let mut evaluated = 0;
    for file in files {
        let markdown = std::fs::read_to_string(&file).unwrap();
        let blocks: Vec<_> = ts_blocks(&markdown)
            .into_iter()
            .filter(|(_, block)| {
                block
                    .lines()
                    .any(|line| line.trim_start().starts_with("import "))
            })
            .collect();
        let named: Vec<_> = blocks
            .iter()
            .filter_map(|(_, block)| block_filename(block).map(|name| (name, block.clone())))
            .collect();
        for (tsx, block) in blocks {
            let directory = tempfile::tempdir().unwrap();
            for (name, source) in &named {
                std::fs::write(directory.path().join(name), source).unwrap();
            }
            let name = block_filename(&block)
                .unwrap_or_else(|| if tsx { "laztty.tsx" } else { "laztty.ts" }.to_owned());
            let path = directory.path().join(&name);
            std::fs::write(&path, &block).unwrap();
            if let Err(error) = evaluate(&path, &block) {
                panic!("{} ({name}): {error:#}\n{block}", file.display());
            }
            evaluated += 1;
        }
    }
    assert!(evaluated >= 10, "expected guide TypeScript examples");
}

#[test]
fn config_ranges_and_empty_programs_fail_at_the_config_call_with_location() {
    let path = Path::new("checked.ts");
    for (source, expected) in [
        (r#"config({ shell: { program: [] } });"#, "shell.program"),
        (
            r#"config({ shell: { program: ["   "] } });"#,
            "shell.program",
        ),
        (
            r#"config({ shell: { program: ["", "x"] } });"#,
            "shell.program",
        ),
        (
            r#"config({ shell: { launchMenu: [{ args: ["  "] }] } });"#,
            "launch command",
        ),
        (r#"config({ font: { family: "  " } });"#, "font.family"),
        (r#"config({ history: { lines: 0 } });"#, "history.lines"),
        (
            r#"config({ history: { lines: 1000001 } });"#,
            "history.lines",
        ),
        (r#"config({ history: { lines: 1.5 } });"#, "history.lines"),
        (
            r#"config({ selection: { wordSeparators: "" } });"#,
            "selection.wordSeparators",
        ),
        (
            r#"config({ mouse: { wheelScrollLines: 0 } });"#,
            "mouse.wheelScrollLines",
        ),
        (
            r#"config({ mouse: { wheelScrollLines: 101 } });"#,
            "mouse.wheelScrollLines",
        ),
        (
            r#"config({ window: { motion: "always" } });"#,
            "window.motion",
        ),
        (
            r#"config({ clipboard: { write: "ask" } });"#,
            "clipboard.write",
        ),
        (
            r#"config({ shell: { env: { term: "xterm-kitty" } } });"#,
            "shell.env",
        ),
        (
            r#"config({ shell: { env: { Path: "x", PATH: "y" } } });"#,
            "shell.env",
        ),
        (r#"config({ font: { size: 0 } });"#, "font.size"),
        (r#"config({ font: { size: 257 } });"#, "font.size"),
        (r#"config({ font: { zoomFactor: 1 } });"#, "font.zoomFactor"),
        (
            r#"config({ font: { zoomFactor: 2.1 } });"#,
            "font.zoomFactor",
        ),
        (r#"config({ window: { cols: 1 } });"#, "window.cols"),
        (r#"config({ window: { rows: 0 } });"#, "window.rows"),
        (
            r#"config({ window: { opacity: -0.1 } });"#,
            "window.opacity",
        ),
        (r#"config({ window: { opacity: NaN } });"#, "window.opacity"),
        (
            r#"config({ window: { toggleOpacity: 1.1 } });"#,
            "window.toggleOpacity",
        ),
        (
            r#"config({ cursor: { blinkInterval: 0 } });"#,
            "cursor.blinkInterval",
        ),
        (
            r#"config({ images: { storageMiB: 0 } });"#,
            "images.storageMiB",
        ),
    ] {
        let error = evaluate(path, &ts(source)).err().expect(source);
        let message = format!("{error:#}");
        assert!(message.contains(expected), "{source}: {message}");
        assert!(message.contains("checked.ts"), "{source}: {message}");
        assert!(message.contains(":2:"), "{source}: {message}");
    }
}

#[test]
fn non_typescript_configuration_files_are_rejected() {
    use crate::options::Options;

    let dir = tempfile::tempdir().unwrap();
    let ts_path = dir.path().join("laztty.ts");
    for extension in ["js", "jsx", "json", "mjs", "cjs"] {
        let path = ts_path.with_extension(extension);
        std::fs::write(&path, ts("config({ font: { size: 99 } });")).unwrap();
        assert!(
            Options::parse(["--config-file".to_owned(), path.display().to_string()].into_iter())
                .is_err(),
            "{extension} must be rejected as an explicit configuration file"
        );
    }
}

#[test]
fn theme_palette_derives_the_optional_colors() {
    let rgb = |n: u32| laztty_terminal_api::Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    };
    let mut theme = Theme {
        foreground: rgb(0x101010),
        background: rgb(0xf0f0f0),
        palette: std::array::from_fn(|i| rgb(0x010101 * (i as u32 + 1))),
        cursor: None,
        cursor_text: None,
        cursor_border: None,
        selection_foreground: None,
        selection_background: None,
        split: None,
        pane_focus_glow: None,
        compose_cursor: None,
        extended: ExtendedPalette::Xterm,
    };
    let palette = theme.palette();
    assert!(!palette.generate_extended);
    assert_eq!(palette.foreground, Some(theme.foreground));
    assert_eq!(palette.background, Some(theme.background));
    assert_eq!(palette.ansi, theme.palette.map(Some));
    assert_eq!(palette.cursor_bg, Some(theme.foreground));
    assert_eq!(palette.cursor_fg, Some(theme.background));
    assert_eq!(palette.cursor_border, Some(theme.foreground));
    assert_eq!(palette.selection_fg, Some(theme.foreground));
    assert_eq!(palette.selection_bg, Some(theme.palette[8]));
    assert_eq!(palette.split, Some(theme.palette[8]));
    assert_eq!(palette.compose_cursor, Some(theme.palette[3]));
    assert_eq!(
        palette.pane_focus_glow(),
        laztty_render::DEFAULT_PANE_FOCUS_GLOW
    );

    // A set cursor color also becomes the border; explicit colors win.
    theme.cursor = Some(rgb(0xaa0000));
    theme.selection_background = Some(rgb(0x00bb00));
    theme.split = Some(rgb(0x0000cc));
    let palette = theme.palette();
    assert_eq!(palette.cursor_bg, Some(rgb(0xaa0000)));
    assert_eq!(palette.cursor_border, Some(rgb(0xaa0000)));
    assert_eq!(palette.selection_bg, Some(rgb(0x00bb00)));
    assert_eq!(palette.split, Some(rgb(0x0000cc)));
    theme.extended = ExtendedPalette::Generate;
    assert!(theme.palette().generate_extended);
}

#[test]
fn a_light_dark_pair_follows_the_appearance_and_a_single_theme_does_not() {
    let pair = ThemeChoice::default();
    assert!(pair.follows_appearance());
    assert_eq!(pair.theme(Appearance::Dark), &LAZTTY_DARK);
    assert_eq!(pair.theme(Appearance::Light), &LAZTTY_LIGHT);
    let single = ThemeChoice::Single(Box::new(LAZTTY_LIGHT));
    assert!(!single.follows_appearance());
    assert_eq!(single.theme(Appearance::Dark), &LAZTTY_LIGHT);
    assert_eq!(Appearance::default(), Appearance::Dark);
}

#[test]
fn the_default_dark_theme_is_the_built_in_colors() {
    use laztty_terminal_api::default_colors as d;
    let palette = ThemeChoice::default().theme(Appearance::Dark).palette();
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
