use super::*;
use crate::config::Appearance;
use crate::{
    config::{Action, KeyResult, evaluate as evaluate_config},
    session_wire::{PaneEvent, ProgramPrompt},
};
use laztty_terminal_api::ShellEvent;

fn evaluate(path: &Path, source: &str) -> Result<Config> {
    evaluate_config(path, source)
}

fn ts(body: &str) -> String {
    format!("import {{ action, config, keymap, on, run }} from \"laztty\";\n{body}\n")
}

fn wait_script_text(cfg: &Config, name: &str) -> String {
    // Returns as soon as the value arrives; the deadline only bounds a hang.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        cfg.shell_handlers.poll(Instant::now());
        let value = {
            let runtime = cfg.shell_handlers.0.as_ref().unwrap();
            let runtime = runtime.borrow();
            runtime.loaded.script.query(name, []).unwrap()
        };
        if let Some(text) = value.as_str()
            && text != "pending"
        {
            return text.to_owned();
        }
        assert!(Instant::now() < deadline, "{name} stayed pending");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn resume_shorthand_is_exact_and_only_auto_enables_unattended_launch() {
    for (value, enabled, auto) in [
        ("\"off\"", false, false),
        ("\"ask\"", true, false),
        ("\"auto\"", true, true),
    ] {
        let source = ts(&format!("config({{ shell: {{ resume: {value} }} }});"));
        let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
        assert_eq!(cfg.program_resume.enabled, enabled, "{value}");
        assert_eq!(cfg.program_resume.auto, auto, "{value}");
    }
    for unsupported in [
        "\"AUTO\"",
        "\"ASK\"",
        "\"allowlist\"",
        "true",
        "42",
        // The rule table is gone; an allowlist is a function now.
        "{ mode: \"allowlist\", rules: [] }",
        "{ mode: \"ask\" }",
        "[\"ask\"]",
    ] {
        let source = ts(&format!(
            "config({{ shell: {{ resume: {unsupported} }} }});"
        ));
        assert!(
            evaluate(Path::new("laztty.ts"), &source).is_err(),
            "{unsupported}"
        );
    }
}

#[test]
fn command_finished_callback_can_set_and_reset_the_cursor_color() {
    let source = ts(r#"
on("commandFinished", (event) => {
  if (event.pane.id !== 27) throw new Error("pane");
  if (event.exitCode % 1 !== 0) throw new Error("exit code");
  if (event.exitCode !== 0) return action.setCursorColor('#f07878');
  return action.setCursorColor();
});
"#);
    let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
    assert!(cfg.shell_handlers.filter().command_finished);
    let result = |exit_code| {
        cfg.shell_handlers.dispatch(
            &PaneEvent {
                pane_id: 27,
                event: ShellEvent::CommandFinished { exit_code },
            },
            &UserVars::default(),
        )
    };
    let outcome = result(-42);
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::SetCursorColor { color: Some(color) }] if color == "#f07878"
    ));
    let outcome = result(0);
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::SetCursorColor { color: None }]
    ));
}

#[test]
fn desktop_notifications_never_reach_script_handlers() {
    // Every handler is registered, yet the window owns notifications: the
    // script filter does not ask for them and a stray one runs no callback.
    let source = ts(r#"
on("commandFinished", () => action.newTab());
on("userVarChanged", () => action.newTab());
"#);
    let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
    let filter = cfg.shell_handlers.filter();
    assert!(!filter.desktop_notifications);
    assert!(filter.command_finished);
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 3,
            event: ShellEvent::DesktopNotification {
                title: "Build".into(),
                body: "done".into(),
            },
        },
        &UserVars::default(),
    );
    assert!(outcome.error.is_none());
    assert!(outcome.actions.is_empty());
}

#[test]
fn user_var_handlers_receive_each_event_and_reload_from_config() {
    use crate::options::Options;
    use laztty_session::Direction;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    let load = || {
        Options::parse(["--config-file".into(), path.display().to_string()].into_iter())
            .unwrap()
            .unwrap()
            .shell_handlers
    };
    std::fs::write(
        &path,
        ts(r#"
let seen = 0;
on("userVarChanged", (event) => {
  if (event.pane.id !== 27) throw new Error("pane");
  if (typeof event.name !== "string") throw new Error("name");
  if (event.value === "timeout") while (true) {}
  if (event.value === "invalid") return true;
  if (event.name === "fallback") return action.focusPane("left");
  if (event.value === "日本") {
    seen = seen + 1;
    return action.resizePane("right", seen);
  }
});
"#),
    )
    .unwrap();
    let user_var = |pane_id, name: &str, value: &str| PaneEvent {
        pane_id,
        event: ShellEvent::UserVarSet {
            name: name.into(),
            value: value.into(),
        },
    };
    let handlers = load();
    let vars = UserVars::default();
    let dispatch = |event: PaneEvent| handlers.dispatch(&event, &vars);
    let outcome = dispatch(user_var(27, "unregistered", ""));
    assert!(outcome.error.is_none() && outcome.actions.is_empty());
    let outcome = dispatch(user_var(27, "navigate", ""));
    assert!(outcome.error.is_none() && outcome.actions.is_empty());
    let outcome = dispatch(user_var(u64::MAX, "navigate", ""));
    let error = outcome.error.unwrap();
    assert!(outcome.actions.is_empty());
    assert!(format!("{error:#}").contains("integer range"));
    let outcome = dispatch(user_var(27, "navigate", "日本"));
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::AdjustPaneSize(Direction::Right, 1)]
    ));
    let outcome = dispatch(user_var(27, "navigate", "invalid"));
    assert!(outcome.error.is_some() && outcome.actions.is_empty());
    let outcome = dispatch(user_var(27, "navigate", "timeout"));
    let error = outcome.error.unwrap();
    assert!(outcome.actions.is_empty());
    assert!(format!("{error:#}").contains("timed out"));
    // The runtime is rebuilt from the same source after a fatal callback.
    let outcome = dispatch(user_var(27, "navigate", "日本"));
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::AdjustPaneSize(Direction::Right, 1)]
    ));
    let outcome = dispatch(user_var(27, "fallback", "set"));
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::ActivatePaneDirection(Direction::Left)]
    ));
    std::fs::write(&path, "").unwrap();
    let handlers = load();
    assert!(handlers.filter().is_empty());
    let outcome = handlers.dispatch(&user_var(27, "navigate", "日本"), &vars);
    assert!(outcome.error.is_none() && outcome.actions.is_empty());
}

#[test]
fn action_factories_decode_every_action_without_aliases() {
    let source = ts(r#"
const values = [
  action.showLauncher(),
  action.newTab(), action.newTab({ args: ["nu"] }), action.newTab({ ssh: "tab-host" }),
  action.newWindow(), action.newWindow({ args: ["nu"] }), action.newWindow({ ssh: "window-host" }),
  action.search(), action.clearScrollback(), action.commandPalette(), action.copyMode(),
  action.copy(), action.paste(), action.copyOrInterrupt(),
  action.scrollPrompts(-1), action.scrollPages(1), action.scrollLines(3),
  action.sendText("hello"), action.splitPane("right"), action.focusPane("left"),
  action.resizePane("down", 2), action.resizeSidebar(-2),
  action.openSidebar(), action.closeSidebar(), action.toggleSidebar(),
  action.activateTabRelative(-1), action.activateTab(-1),
  action.closeTab({ confirm: false }), action.activateKeyTable("resize", { oneShot: true }),
  action.popKeyTable(), action.releaseWebviewFocus(), action.closePane({ confirm: true }),
  action.reloadConfig(), action.minimizeWindow(), action.toggleMaximizeWindow(),
  action.increaseFontSize(), action.decreaseFontSize(), action.resetFontSize(),
  action.toggleFullScreen(), action.toggleBackdrop(), action.setCursorColor('#f07878'),
];
if (values.length !== 41) throw new Error("action count");
if (action.show_launcher !== undefined || action.SpawnTab !== undefined) throw new Error("alias");
const names = Object.keys(action).sort().join(",");
const expected = "activateKeyTable,activateTab,activateTabRelative,clearScrollback,closePane,closeSidebar,closeTab,commandPalette,copy,copyMode,copyOrInterrupt,decreaseFontSize,focusPane,increaseFontSize,minimizeWindow,newTab,newWindow,openSidebar,paste,popKeyTable,releaseWebviewFocus,reloadConfig,resetFontSize,resizePane,resizeSidebar,scrollLines,scrollPages,scrollPrompts,search,sendText,setCursorColor,showLauncher,splitPane,toggleBackdrop,toggleFullScreen,toggleMaximizeWindow,toggleSidebar";
if (names !== expected) throw new Error("action names: " + names);
for (let index = 0; index < values.length; index++) {
  keymap.set("n", "key" + index, values[index]);
}
keymap.set("resize", "q", action.popKeyTable());
"#);
    let cfg = evaluate(Path::new("actions.ts"), &source).unwrap();
    assert_eq!(cfg.keymap.bindings().count(), 42);
}

#[test]
fn no_argument_actions_reject_explicit_targets() {
    for name in ["search", "clearScrollback", "copy", "paste"] {
        for args in ["\"CurrentSelectionOrEmptyString\"", "null"] {
            let source = ts(&format!(r#"keymap.set("n","x",action.{name}({args}));"#));
            let error = evaluate(Path::new("actions.ts"), &source).err().unwrap();
            assert!(
                format!("{error:#}").contains("expects no arguments"),
                "{name}({args})"
            );
        }
    }
}

#[test]
fn typescript_profile_applies_settings_and_named_mode_bindings() {
    use crate::{
        config::Action,
        options::{Background, Options},
    };
    use laztty_session::Direction;
    use laztty_terminal_api::{ColorOutput, KeyModifiers};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        VK_ESCAPE, VK_F9, VK_F12, VK_LEFT, VK_OEM_MINUS, VK_OEM_PLUS, VK_RIGHT,
    };

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    let source = ts(r##"
import { lazttyDark } from "laztty/themes";
config({
  shell: {
    program: ["cmd.exe"],
    launchMenu: [{ label: "Shell", args: ["cmd.exe"] }],
    colorOutput: "always",
  },
  font: { family: "Consolas", size: 11, zoomFactor: 1.125, syntheticBold: true },
  window: {
    cols: 92, rows: 34, startMaximized: true,
    decorations: "title-resize", backdrop: "acrylic",
    opacity: 0.625, toggleOpacity: 0.75,
    titleBar: { accent: '#123456' },
  },
  theme: {
    ...lazttyDark,
    paneFocusGlow: '#9dc7f4',
    palette: { ...lazttyDark.palette, black: '#101010', brightWhite: '#ffffff' },
  },
  cursor: { style: "bar", blink: false, blinkInterval: 420, jumpTrail: true },
  mouse: { reportUnmodifiedAuxiliaryButtons: false },
});
keymap.leader = "<C-Space>";
keymap.timeout = 1000;
keymap.set("n", "<F12>", action.toggleFullScreen());
keymap.set("n", "<C-c>", action.copyOrInterrupt());
keymap.set("resize", "<Left>", action.resizePane("left", 1));
keymap.set("resize", "<Right>", action.resizePane("right", 2));
keymap.set("resize", "o", action.openSidebar());
keymap.set("resize", "c", action.closeSidebar());
keymap.set("resize", "t", action.toggleSidebar());
keymap.set("resize", "=", action.resizeSidebar(2));
keymap.set("resize", "-", action.resizeSidebar(-3));
keymap.set("resize", "<Esc>", action.popKeyTable());
keymap.set("n", "<F9>", action.activateKeyTable("resize", { oneShot: false }));
"##);
    std::fs::write(&path, source).unwrap();
    let options =
        Options::parse(["--config-file".to_owned(), path.display().to_string()].into_iter())
            .unwrap()
            .unwrap();
    let rgb = |hex| crate::config::parse_rgb(hex).unwrap();

    assert_eq!(options.default_command, ["cmd.exe"]);
    assert_eq!(options.launch_menu[0].args, ["cmd.exe"]);
    assert_eq!(options.color_output, ColorOutput::Always);
    assert_eq!(options.font.as_deref(), Some("Consolas"));
    assert_eq!(options.font_size, 11.);
    assert_eq!(options.font_zoom_factor, 1.125);
    assert!(matches!(options.background, Background::Acrylic));
    assert_eq!(
        (options.opacity, options.backdrop_toggle_opacity),
        (0.625, 0.75)
    );
    assert!(options.synthetic_bold && options.start_maximized);
    assert!(!options.resize_only && !options.report_unmodified_auxiliary_buttons);
    assert_eq!(options.initial_grid, (92, 34));
    assert_eq!(options.blink_rate, 420);
    assert!(options.cursor_jump_trail);
    assert_eq!(
        options.cursor_style.terminal(),
        (laztty_terminal_api::CursorShape::Beam, false)
    );
    assert_eq!(options.status_line.accent, rgb("#123456"));
    assert_eq!(options.palette.split, Some(rgb("#7b8496")));
    assert_eq!(options.palette.pane_focus_glow(), rgb("#9dc7f4"));
    assert_eq!(options.palette.selection_fg, Some(rgb("#ffffff")));
    assert_eq!(options.palette.selection_bg, Some(rgb("#3c4048")));
    assert_eq!(options.palette.compose_cursor, Some(rgb("#ffbd5e")));
    assert_eq!(options.palette.ansi[0], Some(rgb("#101010")));
    assert_eq!(options.palette.ansi[15], Some(rgb("#ffffff")));

    let plain = KeyModifiers::default();
    let ctrl = KeyModifiers {
        ctrl: true,
        ..plain
    };
    assert!(matches!(
        options.keys.lookup(VK_F12, plain),
        Some(Action::ToggleFullScreen)
    ));
    assert!(matches!(
        options.keys.lookup(u16::from(b'C'), ctrl),
        Some(Action::CopyOrInterrupt)
    ));
    assert!(
        matches!(options.keys.lookup(VK_F9, plain), Some(Action::ActivateKeyTable(table))
            if table.name == "resize" && !table.one_shot)
    );
    for (key, direction, cells) in [
        (VK_LEFT, Direction::Left, 1),
        (VK_RIGHT, Direction::Right, 2),
    ] {
        assert!(matches!(options.keys.table_lookup("resize", key, plain),
            Some(Action::AdjustPaneSize(got, count)) if *got == direction && *count == cells));
    }
    for (key, expected) in [(b'O', Some(true)), (b'C', Some(false)), (b'T', None)] {
        assert!(
            matches!(options.keys.table_lookup("resize", u16::from(key), plain),
            Some(Action::SetSidebarOpen(open)) if *open == expected)
        );
    }
    for (key, columns) in [(VK_OEM_PLUS, 2), (VK_OEM_MINUS, -3)] {
        assert!(matches!(options.keys.table_lookup("resize", key, plain),
            Some(Action::AdjustSidebarWidth(got)) if *got == columns));
    }
    assert!(matches!(
        options.keys.table_lookup("resize", VK_ESCAPE, plain),
        Some(Action::PopKeyTable)
    ));
}

#[test]
fn key_functions_read_pane_user_vars_and_return_an_action_or_pass() {
    use laztty_session::Direction;

    let cfg = evaluate(
        Path::new("laztty.ts"),
        &ts(r#"
keymap.set("n", "<C-h>", (event) => {
  if (event.pane.id !== 27) throw new Error("pane");
  if (event.pane.userVars.IS_NVIM === "true") return "pass";
  return action.focusPane("left");
});
keymap.set("modal", "x", () => { while (true) {} });
keymap.set("n", "<C-l>", () => action.newTab());
keymap.set("n", "<C-k>", () => "Up");
keymap.set("n", "<C-j>", () => ({ kind: "KeyCallback", value: 0 }));
keymap.set("direct", "y", () => action.popKeyTable());
"#),
    )
    .unwrap();
    let index = |key: &str, mods: &str, table: Option<&str>| {
        let mods = laztty_terminal_api::KeyModifiers {
            ctrl: mods == "CTRL",
            ..Default::default()
        };
        let vk = u16::from(key.as_bytes()[0].to_ascii_uppercase());
        let Some(Action::KeyCallback(index)) =
            cfg.keymap.table_lookup(table.unwrap_or("n"), vk, mods)
        else {
            panic!("{key} is not bound to a function");
        };
        *index
    };
    let vars = |entries: &[(&str, &str)]| {
        UserVars::from_entries(entries.iter().map(|&(k, v)| (k.into(), v.into()))).unwrap()
    };
    let key = |index, user_vars: &UserVars| cfg.shell_handlers.key(index, 27, user_vars);

    let left = index("h", "CTRL", None);
    assert!(matches!(
        key(left, &vars(&[])).unwrap(),
        KeyResult::Action(Action::ActivatePaneDirection(Direction::Left))
    ));
    assert!(matches!(
        key(left, &vars(&[("IS_NVIM", "true")])).unwrap(),
        KeyResult::Pass
    ));
    assert!(matches!(
        key(index("l", "CTRL", None), &vars(&[])).unwrap(),
        KeyResult::Action(Action::SpawnTab)
    ));
    assert!(key(index("k", "CTRL", None), &vars(&[])).is_err());
    let error = key(index("j", "CTRL", None), &vars(&[])).err().unwrap();
    assert!(format!("{error:#}").contains("expected a laztty action"));
    assert!(matches!(
        key(index("y", "", Some("direct")), &vars(&[])).unwrap(),
        KeyResult::Action(Action::PopKeyTable)
    ));
    let error = key(index("x", "", Some("modal")), &vars(&[]))
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("timed out"));
    // The runtime is rebuilt from the same source after a fatal callback.
    assert!(matches!(
        key(left, &vars(&[("IS_NVIM", "true")])).unwrap(),
        KeyResult::Pass
    ));
    assert!(matches!(
        key(left, &vars(&[])).unwrap(),
        KeyResult::Action(Action::ActivatePaneDirection(Direction::Left))
    ));
}

#[test]
fn typescript_profiles_still_reject_unknown_fields_and_invalid_values() {
    let path = Path::new("laztty.ts");
    for (source, expected) in [
        (r#"config({ initial_row: 30 });"#, "unknown field"),
        (
            r#"config({ theme: { split_line: '#ffffff' } });"#,
            "unknown field",
        ),
        (r#"config({ colors: {} });"#, "unknown field"),
        (
            r#"config({ window: { titleBar: { accent_tint: '#ffffff' } } });"#,
            "unknown field",
        ),
        (
            r#"config({ shell: { program: { 1: "cmd.exe", name: "Shell" } } });"#,
            "shell.program",
        ),
        (
            "config({ window: { cols: 1 } });",
            "window.cols must be between 2 and 32767",
        ),
        (
            r#"keymap.set("n", "x", action.resizePane("left", 0));"#,
            "expected positive cell count",
        ),
        (
            r#"keymap.set("n", "x", action.resizePane("left", 1, 2));"#,
            "resizePane expects direction and cell count",
        ),
        (
            "keymap.set(\"n\", \"x\", action.resizeSidebar(0));",
            "non-zero column count",
        ),
        (
            "keymap.set(\"n\", \"x\", action.resizeSidebar(1.5));",
            "non-zero column count",
        ),
        (r#"on("unknownEvent", () => {});"#, "unknown event"),
        (r#"on("userVarChanged", 1);"#, "handler function"),
        (
            r#"keymap.set("n", "a", () => {}); keymap.set("n", "b", { kind: "KeyCallback", value: 999 });"#,
            "expected a laztty action",
        ),
        (
            r#"keymap.set("n", "a", "<S-1>");"#,
            "use the resulting character literally",
        ),
        (
            r#"keymap.set("n", "a", "<S-/>");"#,
            "use the resulting character literally",
        ),
        (
            r#"keymap.set("n", "a", { kind: "KeyCallback", value: 0 });"#,
            "expected a laztty action",
        ),
        (
            r#"on("userVarChanged", { kind: "KeyCallback", value: 0 });"#,
            "handler function",
        ),
        (
            r#"config({ scroll: { historyLines: 100 } });"#,
            "unknown field",
        ),
        (r#"config({ shell: { env: { A: 1 } } });"#, "shell.env.A"),
        (r#"config({ font: { lineHeight: 1.2 } });"#, "unknown field"),
    ] {
        let error = evaluate(path, &ts(source)).err().expect(source);
        assert!(error.to_string().contains(expected), "{source}: {error:#}");
    }
}

#[test]
fn appearance_recipe_uses_the_terminal_config() {
    let source = ts(r##"
import { lazttyDark } from "laztty/themes";
config({
  font: { family: "Cascadia Mono", size: 13.5 },
  window: { backdrop: "acrylic", opacity: 0.85 },
  cursor: { style: "bar", blink: true, blinkInterval: 500, jumpTrail: true },
  theme: {
    ...lazttyDark,
    foreground: '#e6e8eb', background: '#171a20',
    cursorText: '#171a20', cursor: '#ffd166', cursorBorder: '#ffd166',
    paneFocusGlow: '#9dc7f4',
  },
});
"##);
    let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
    assert_eq!(cfg.font.as_deref(), Some("Cascadia Mono"));
    assert_eq!(cfg.font_size, 13.5);
    assert_eq!(cfg.window_background_opacity, Some(0.85));
    assert!(matches!(
        cfg.win32_system_backdrop,
        crate::config::Backdrop::Acrylic
    ));
    assert_eq!(
        cfg.default_cursor_style.terminal(),
        (laztty_terminal_api::CursorShape::Beam, true)
    );
    assert_eq!(cfg.cursor_blink_rate, 500);
    assert!(cfg.cursor_jump_trail);
    let bare = evaluate(Path::new("laztty.ts"), &ts("")).unwrap();
    assert!(!bare.cursor_jump_trail);
    let palette = cfg.theme.theme(Appearance::Light).palette();
    let color = |hex| Some(crate::config::parse_rgb(hex).unwrap());
    assert_eq!(palette.foreground, color("#e6e8eb"));
    assert_eq!(palette.background, color("#171a20"));
    assert_eq!(palette.cursor_fg, color("#171a20"));
    assert_eq!(palette.cursor_bg, color("#ffd166"));
    assert_eq!(palette.cursor_border, color("#ffd166"));
    assert_eq!(Some(palette.pane_focus_glow()), color("#9dc7f4"));
}

#[test]
fn pane_focus_glow_defaults_and_requires_rgb() {
    let path = Path::new("laztty.ts");
    let cfg = evaluate(path, &ts("")).unwrap();
    let palette = cfg.theme.theme(Appearance::Dark).palette();
    assert_eq!(
        palette.pane_focus_glow(),
        crate::config::parse_rgb("#8edbb4").unwrap()
    );

    let source = format!(
        "{IMPORTS}\nconfig({{\n  theme: {{\n    ...lazttyDark, paneFocusGlow: '#1234',\n  }},\n}});\n"
    );
    let error = evaluate(path, &source).err().unwrap();
    let message = format!("{error:#}");
    assert!(message.contains("theme.paneFocusGlow"), "{message}");
    assert!(message.contains("expected #RRGGBB"), "{message}");
    assert!(message.contains("laztty.ts:2"), "{message}");
}

/// One line, so that `config(` stays on line 2 for the location checks.
const IMPORTS: &str =
    "import { config } from \"laztty\"; import { lazttyDark, lazttyLight } from \"laztty/themes\";";

#[test]
fn theme_values_are_validated_in_config_with_line_numbers() {
    let path = Path::new("colors.ts");
    for (expected, theme) in [
        (
            "theme.foreground: invalid color",
            "{ ...lazttyDark, foreground: '#1234' }",
        ),
        (
            "theme.palette.red: invalid color",
            "{ ...lazttyDark, palette: { ...lazttyDark.palette, red: 'bad' } }",
        ),
        (
            "theme.palette.brightCyan is required",
            "{ ...lazttyDark, palette: { ...lazttyDark.palette, brightCyan: undefined } }",
        ),
        (
            "theme.palette is required",
            "{ foreground: '#000000', background: '#ffffff' }",
        ),
        (
            "theme.background is required",
            "{ ...lazttyDark, background: undefined }",
        ),
        (
            "theme.selection.background is required",
            "{ ...lazttyDark, selection: { foreground: '#000000' } }",
        ),
        (
            "theme.dark.cursor: invalid color",
            "{ light: lazttyLight, dark: { ...lazttyDark, cursor: 'white' } }",
        ),
        (
            "theme.dark is required with theme.light",
            "{ light: lazttyLight }",
        ),
        (
            "theme.light is required with theme.dark",
            "{ dark: lazttyDark }",
        ),
        (
            "theme with light and dark takes no other fields",
            "{ light: lazttyLight, dark: lazttyDark, background: '#000000' }",
        ),
        (
            "theme.light cannot contain another light/dark pair",
            "{ light: { light: lazttyLight, dark: lazttyDark }, dark: lazttyDark }",
        ),
        (
            "unknown field",
            "{ ...lazttyDark, palette: { ...lazttyDark.palette, orange: '#ff8800' } }",
        ),
    ] {
        let source = format!("{IMPORTS}\nconfig({{\n  theme: {theme},\n}});\n");
        let error = evaluate(path, &source).err().expect(expected);
        let message = format!("{error:#}");
        assert!(message.contains(expected), "{expected}: {message}");
        assert!(message.contains("colors.ts:2"), "{expected}: {message}");
    }
}

#[test]
fn extended_palette_is_xterm_unless_generate_is_chosen() {
    use crate::config::ExtendedPalette;
    let theme = |extended: &str| {
        let source = format!("{IMPORTS}\nconfig({{ theme: {{ ...lazttyDark{extended} }} }});\n");
        evaluate(Path::new("laztty.ts"), &source)
    };
    let extended = |cfg: Config| cfg.theme.theme(Appearance::Dark).extended;
    assert_eq!(extended(theme("").unwrap()), ExtendedPalette::Xterm);
    assert_eq!(
        extended(theme(", extended: 'xterm'").unwrap()),
        ExtendedPalette::Xterm
    );
    let generated = theme(", extended: 'generate'").unwrap();
    assert!(
        generated
            .theme
            .theme(Appearance::Dark)
            .palette()
            .generate_extended
    );
    let message = format!("{:#}", theme(", extended: 'cube'").err().unwrap());
    assert!(
        message.contains("theme.extended expects 'xterm' or 'generate'"),
        "{message}"
    );
}

#[test]
fn built_in_laztty_themes_match_the_default_theme() {
    // `laztty/themes` and the Rust defaults describe the same two themes.
    let source =
        format!("{IMPORTS}\nconfig({{ theme: {{ light: lazttyLight, dark: lazttyDark }} }});\n");
    let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
    assert_eq!(cfg.theme, crate::config::ThemeChoice::default());
    let bare = evaluate(Path::new("laztty.ts"), &ts("")).unwrap();
    assert_eq!(bare.theme, crate::config::ThemeChoice::default());
}

#[test]
fn every_built_in_theme_loads_and_light_themes_have_light_backgrounds() {
    let names = [
        ("lazttyDark", false),
        ("lazttyLight", true),
        ("catppuccinLatte", true),
        ("catppuccinMocha", false),
        ("tokyoNightDay", true),
        ("tokyoNight", false),
        ("gruvboxLight", true),
        ("gruvboxDark", false),
        ("githubLight", true),
        ("githubDark", false),
        ("rosePineDawn", true),
        ("rosePine", false),
    ];
    let declared = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guide/docs/types/laztty.d.ts"),
    )
    .unwrap();
    let module = &declared[declared.find("declare module \"laztty/themes\"").unwrap()..];
    let module = &module[..module.find("\n}").unwrap()];
    let exported: Vec<_> = module
        .lines()
        .filter_map(|line| line.trim().strip_prefix("export const "))
        .map(|line| line.split(':').next().unwrap())
        .collect();
    assert_eq!(exported, names.map(|(name, _)| name));
    let mut backgrounds = Vec::new();
    for (name, light) in names {
        let source = format!(
            "import {{ config }} from \"laztty\";\nimport {{ {name} }} from \"laztty/themes\";\nconfig({{ theme: {name} }});\n"
        );
        let cfg =
            evaluate(Path::new("laztty.ts"), &source).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        let crate::config::ThemeChoice::Single(theme) = cfg.theme else {
            panic!("{name} is not a single theme");
        };
        let luminance = |c: laztty_terminal_api::Rgb| {
            (0.299 * f64::from(c.r) + 0.587 * f64::from(c.g) + 0.114 * f64::from(c.b)) / 255.
        };
        assert_eq!(luminance(theme.background) > 0.5, light, "{name}");
        // Text must stand out from the background in every theme.
        assert!(
            (luminance(theme.foreground) - luminance(theme.background)).abs() > 0.4,
            "{name}"
        );
        backgrounds.push(theme.background);
    }
    backgrounds.sort_by_key(|c| (c.r, c.g, c.b));
    backgrounds.dedup();
    assert_eq!(
        backgrounds.len(),
        names.len(),
        "two themes share a background"
    );
}

#[test]
fn config_file_rejects_removed_static_webview_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    std::fs::write(
        &path,
        ts(r#"config({ webview: { html: "index.html", columns: 2, rows: 1 } });"#),
    )
    .unwrap();
    let error = crate::options::Options::parse(
        ["--config-file".into(), path.to_str().unwrap().into()].into_iter(),
    )
    .err()
    .expect("webview must not be silently ignored");
    let diagnostic = format!("{error:#}");
    assert!(
        diagnostic.contains("unknown field") && diagnostic.contains("webview"),
        "{diagnostic}"
    );
}

#[test]
fn recovery_function_is_local_single_use_and_only_skip_or_auto_bypass_review() {
    use crate::config::ResumeChoice::{Ask, Auto, Skip};
    let run = |body: &str| {
        let source = ts(&format!(
            "config({{ shell: {{ resume: (p) => {{ {body} }} }} }});"
        ));
        let mut config = evaluate(Path::new("laztty.ts"), &source).unwrap();
        assert!(config.program_resume.enabled);
        // The session never resumes on its own; each answer comes from the window.
        assert!(!config.program_resume.auto);
        let review = config.shell_handlers.take_resume_review().unwrap();
        assert!(config.shell_handlers.take_resume_review().is_none());
        review
    };
    let mut prompt = ProgramPrompt {
        id: 100,
        pane: 21,
        layout: 1,
        image: Some(r"C:\Apps\editor.exe".into()),
        argv: vec!["editor".into(), "".into(), "a b".into()],
        cwd: r"C:\Work".into(),
        source: "not exposed".into(),
        reason: None,
        job: true,
        policy_eligible: true,
    };
    let mut filter = run(r##"
if (typeof io !== "undefined" || typeof os !== "undefined" || typeof debug !== "undefined") {
  throw new Error("globals");
}
let count = 0;
for (const key in p) count++;
if (count !== 4) throw new Error("fields");
if (p.owner !== "shell" || p.cwd !== "C:\\Work" || p.executable !== "C:\\Apps\\editor.exe") {
  throw new Error("candidate");
}
if (p.argv.length !== 3 || p.argv[0] !== "editor" || p.argv[1] !== "" || p.argv[2] !== "a b") {
  throw new Error("argv");
}
return "skip";
"##);
    assert!(filter.first_inspection(prompt.pane));
    assert!(!filter.first_inspection(prompt.pane));
    assert_eq!(filter.decide(&prompt), Skip);
    prompt.id += 1;
    assert_eq!(
        filter.decide(&prompt),
        Ask,
        "reopening the pane must not call the function again"
    );

    prompt.job = false;
    assert_eq!(
        run(r#"if (p.owner !== "root") throw new Error("owner"); return "skip";"#).decide(&prompt),
        Skip
    );
    assert_eq!(run(r#"return "auto";"#).decide(&prompt), Auto);
    for body in [
        r#"return "ask";"#,
        r#"return "AUTO";"#,
        r#"return "skip ";"#,
        "return true;",
        "return {};",
        "return null;",
        r#"throw new Error("failed");"#,
        r#"while (true) {} return "skip";"#,
    ] {
        assert_eq!(run(body).decide(&prompt), Ask, "{body}");
    }

    // If the server cannot verify the candidate, even a callback that always skips
    // must not be called. Its private counter verifies that no data were delivered.
    let mut cfg = evaluate(
        Path::new("laztty.ts"),
        &ts(r#"
let n = 0;
config({ shell: { resume: (p) => { n = n + 1; return n === 1 ? "auto" : "ask"; } } });
"#),
    )
    .unwrap();
    let mut filter = cfg.shell_handlers.take_resume_review().unwrap();
    prompt.policy_eligible = false;
    assert_eq!(filter.decide(&prompt), Ask);
    prompt.pane += 1;
    prompt.policy_eligible = true;
    assert_eq!(filter.decide(&prompt), Auto);
    // A candidate the server could not resolve never reaches the function either.
    prompt.pane += 1;
    prompt.reason = Some("The working directory is unavailable.".into());
    assert_eq!(filter.decide(&prompt), Ask);
}

#[test]
fn key_handler_pass_and_undefined_differ_and_handlers_register_multiple_times() {
    let cfg = evaluate(
        Path::new("laztty.ts"),
        &ts(r#"
const off = on("commandFinished", () => action.showLauncher());
on("commandFinished", () => action.newTab());
on("commandFinished", () => action.search());
keymap.set("n", "p", () => "pass");
keymap.set("n", "u", () => undefined);
off();
"#),
    )
    .unwrap();
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 5,
            event: ShellEvent::CommandFinished { exit_code: 1 },
        },
        &UserVars::default(),
    );
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::SpawnTab, Action::Search]
    ));
    let index = |key: u8| {
        let vk = u16::from(key.to_ascii_uppercase());
        let Some(Action::KeyCallback(index)) = cfg.keymap.lookup(vk, Default::default()) else {
            panic!("function");
        };
        *index
    };
    let vars = UserVars::default();
    assert!(matches!(
        cfg.shell_handlers.key(index(b'p'), 5, &vars).unwrap(),
        KeyResult::Pass
    ));
    assert!(matches!(
        cfg.shell_handlers.key(index(b'u'), 5, &vars).unwrap(),
        KeyResult::Consumed
    ));
}

#[test]
fn async_event_handler_is_accepted_and_uses_poll() {
    let source = ts(r#"
let finished = false;
on("commandFinished", async () => {
  await new Promise((resolve) => setTimeout(resolve, 5));
  finished = true;
  run(action.newTab());
});
export function state() { return String(finished); }
"#);
    let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 5,
            event: ShellEvent::CommandFinished { exit_code: 0 },
        },
        &UserVars::default(),
    );
    assert!(
        outcome.error.is_none(),
        "{:?}",
        outcome.error.map(|e| format!("{e:#}"))
    );
    assert!(outcome.async_pending);
    std::thread::sleep(Duration::from_millis(10));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut actions = outcome.actions;
    while actions.is_empty() && Instant::now() < deadline {
        let polled = cfg.shell_handlers.poll(Instant::now());
        assert!(polled.error.is_none());
        actions.extend(polled.actions);
        if actions.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(matches!(actions.as_slice(), [Action::SpawnTab]));
    let state = cfg.shell_handlers.0.as_ref().unwrap();
    let state = state.borrow();
    assert_eq!(
        state.loaded.script.query("state", []).unwrap().as_str(),
        Some("true")
    );
}

#[test]
fn top_level_exec_completion_survives_until_the_initial_poll() {
    let source = ts(r#"
import { exec } from "laztty";
config({ script: { timeLimit: 1000 } });
let output = "pending";
export function result() { return output; }
exec(["cmd.exe", "/d", "/c", "exit /b 0"]).then(() => { output = "done"; });
"#);
    let cfg = evaluate(Path::new("exec-top-level.ts"), &source).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut text = String::from("pending");
    while text == "pending" && Instant::now() < deadline {
        cfg.shell_handlers.poll(Instant::now());
        let runtime = cfg.shell_handlers.0.as_ref().unwrap();
        let runtime = runtime.borrow();
        text = runtime
            .loaded
            .script
            .query("result", [])
            .unwrap()
            .as_str()
            .unwrap_or("pending")
            .to_owned();
        if text == "pending" {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(text, "done");
}

#[test]
fn memory_limit_failure_rebuilds_the_runtime() {
    let cfg = evaluate(
        Path::new("laztty.ts"),
        &ts(r#"
keymap.set("n", "m", () => {
  const all = [];
  while (true) all.push(new Array(1024).fill(0));
});
keymap.set("n", "a", () => action.newTab());
"#),
    )
    .unwrap();
    let index = |key: u8| {
        let vk = u16::from(key.to_ascii_uppercase());
        let Some(Action::KeyCallback(index)) = cfg.keymap.lookup(vk, Default::default()) else {
            panic!("function");
        };
        *index
    };
    let vars = UserVars::default();
    assert!(cfg.shell_handlers.key(index(b'm'), 5, &vars).is_err());
    assert!(matches!(
        cfg.shell_handlers.key(index(b'a'), 5, &vars).unwrap(),
        KeyResult::Action(Action::SpawnTab)
    ));
}

#[test]
fn config_calls_replace_top_level_groups_and_keep_other_groups() {
    let cfg = evaluate(
        Path::new("merge.ts"),
        &ts(r#"
import { lazttyDark } from "laztty/themes";
config({
  font: { family: "First", size: 13 },
  theme: { ...lazttyDark, split: '#111111' },
});
config({ font: { size: 20 } });
"#),
    )
    .unwrap();
    assert_eq!(cfg.font.as_deref(), Some("UDEV Gothic 35NFLG"));
    assert_eq!(cfg.font_size, 20.);
    assert_eq!(
        cfg.theme.theme(Appearance::Dark).split,
        Some(crate::config::parse_rgb("#111111").unwrap())
    );
}

#[test]
fn errors_include_file_name_and_line_number() {
    let source = "import { config } from \"laztty\";\nconfig({\n  font: { size: \"bad\" },\n});\n";
    let error = evaluate(Path::new("located.ts"), source).err().unwrap();
    let message = format!("{error:#}");
    assert!(message.contains("located.ts"), "{message}");
    assert!(
        message.contains("font.size") || message.contains("font: { size"),
        "{message}"
    );
    let error = evaluate(
        Path::new("syntax.ts"),
        "import { config } from \"laztty\";\n\nconst = ;\n",
    )
    .err()
    .unwrap();
    let message = format!("{error:#}");
    assert!(
        message.contains("syntax.ts") && message.contains('3'),
        "{message}"
    );
    let error = evaluate(
        Path::new("runtime.ts"),
        "import { config } from \"laztty\";\n\nthrow new Error(\"boom\");\n",
    )
    .err()
    .unwrap();
    let message = format!("{error:#}");
    assert!(message.contains("runtime.ts"), "{message}");
    assert!(message.contains('3'), "{message}");
}

#[test]
fn calls_after_evaluation_are_rejected() {
    let cfg = evaluate(
        Path::new("post.ts"),
        &ts(r#"
let caught = 0;
keymap.set("n", "x", () => {
  try { config({}); } catch (error) { caught++; }
  try { keymap.set("n", "y", "z"); } catch (error) { caught++; }
  try { keymap.del("n", "x"); } catch (error) { caught++; }
  try { on("commandFinished", () => {}); } catch (error) { caught++; }
  if (caught !== 4) throw new Error("not rejected: " + caught);
  return action.newTab();
});
"#),
    )
    .unwrap();
    let Some(Action::KeyCallback(index)) = cfg.keymap.lookup(u16::from(b'X'), Default::default())
    else {
        panic!("function");
    };
    assert!(matches!(
        cfg.shell_handlers
            .key(*index, 5, &UserVars::default())
            .unwrap(),
        KeyResult::Action(Action::SpawnTab)
    ));
}

#[test]
fn defaults_match_the_documented_configuration_values() {
    use crate::config::{Backdrop, ClipboardReadPolicy, CursorStyle, Decorations};
    use laztty_terminal_api::{ColorOutput, CursorShape, KittyGraphicsOptions};
    let cfg = evaluate(Path::new("laztty.ts"), &ts("")).unwrap();
    assert_eq!(cfg.default_prog, ["nu"]);
    assert!(!cfg.program_resume.enabled);
    assert!(!cfg.program_resume.auto);
    assert!(cfg.launch_menu.is_empty());
    assert_eq!(cfg.color_output, ColorOutput::Always);
    assert_eq!(cfg.font.as_deref(), Some("UDEV Gothic 35NFLG"));
    assert_eq!(cfg.font_size, 11.);
    assert_eq!(cfg.font_zoom_factor, 1.1);
    assert!(cfg.synthetic_bold);
    assert!(matches!(cfg.window_decorations, Decorations::Resize));
    assert_eq!(cfg.window_background_opacity, None);
    assert_eq!(cfg.backdrop_toggle_opacity, 0.7);
    assert!(matches!(cfg.win32_system_backdrop, Backdrop::Acrylic));
    assert_eq!(
        cfg.status_line,
        crate::status_line::StatusLineOptions::default()
    );
    assert_eq!(
        cfg.status_line.background,
        crate::config::parse_rgb("#181825").unwrap()
    );
    assert_eq!(
        cfg.status_line.surface,
        crate::config::parse_rgb("#313244").unwrap()
    );
    assert_eq!(
        cfg.status_line.accent,
        crate::config::parse_rgb("#89b4fa").unwrap()
    );
    assert_eq!((cfg.initial_cols, cfg.initial_rows), (80, 25));
    assert!(cfg.start_maximized);
    assert_eq!(cfg.clipboard_read, ClipboardReadPolicy::Ask);
    assert!(!cfg.report_unmodified_auxiliary_buttons);
    assert_eq!(cfg.kitty_graphics, KittyGraphicsOptions::default());
    assert_eq!(
        cfg.default_cursor_style.terminal(),
        (CursorShape::Block, true)
    );
    assert_eq!(cfg.cursor_blink_rate, 500);
    assert!(!cfg.cursor_jump_trail);

    let palette = cfg.theme.theme(Appearance::Dark).palette();
    let rgb = |hex| Some(crate::config::parse_rgb(hex).unwrap());
    assert_eq!(palette.foreground, rgb("#ffffff"));
    assert_eq!(palette.background, rgb("#16181a"));
    assert_eq!(palette.split, rgb("#7b8496"));
    assert_eq!(
        palette.pane_focus_glow(),
        crate::config::parse_rgb("#8edbb4").unwrap()
    );
    assert_eq!(palette.cursor_fg, rgb("#16181a"));
    assert_eq!(palette.cursor_bg, rgb("#ffffff"));
    assert_eq!(palette.cursor_border, rgb("#ffffff"));
    assert_eq!(palette.selection_fg, rgb("#ffffff"));
    assert_eq!(palette.selection_bg, rgb("#3c4048"));
    assert_eq!(palette.compose_cursor, rgb("#ffbd5e"));
    // Keep the default cursor-style variant explicit so a default change is noticed.
    assert!(matches!(
        cfg.default_cursor_style,
        CursorStyle::BlinkingBlock
    ));
}

fn action_count(cfg: &Config) -> usize {
    let handlers = cfg.shell_handlers.0.as_ref().expect("runtime");
    handlers.borrow().loaded.state.borrow().actions.len()
}

fn key_index(cfg: &Config, key: u8) -> usize {
    let vk = u16::from(key.to_ascii_uppercase());
    let Some(Action::KeyCallback(index)) = cfg.keymap.lookup(vk, Default::default()) else {
        panic!("function");
    };
    *index
}

#[test]
fn cyclic_and_oversized_values_are_rejected_for_config_actions_and_keymap_options() {
    let path = Path::new("cycles.ts");
    for source in [
        r#"const o = {}; o.self = o; config({ theme: { foreground: o } });"#,
        r#"const o = {}; o.self = o; action.newTab(o);"#,
        r#"const o = {}; o.self = o; keymap.set("n", "a", "x", o);"#,
    ] {
        assert!(evaluate(path, &ts(source)).is_err(), "{source}");
    }
    for (source, expected) in [
        (
            r#"let o = {}; const root = o; for (let i = 0; i < 70; i++) { o.next = {}; o = o.next; } config({ theme: { foreground: root } });"#,
            "nested too deeply",
        ),
        (
            r#"let o = {}; const root = o; for (let i = 0; i < 70; i++) { o.next = {}; o = o.next; } action.newTab({ args: root });"#,
            "nested too deeply",
        ),
        (
            r#"config({ shell: { program: new Array(65537).fill("x") } });"#,
            "too many values",
        ),
        (
            r#"action.newTab({ args: new Array(65537).fill("x") });"#,
            "too many values",
        ),
    ] {
        let error = evaluate(path, &ts(source)).err().expect(source);
        assert!(
            format!("{error:#}").contains(expected),
            "{source}: {error:#}"
        );
    }
}

#[test]
fn null_is_rejected_while_omission_and_undefined_are_unspecified() {
    let path = Path::new("nulls.ts");
    for source in [
        r#"config({ font: { family: null } });"#,
        r#"config({ window: { opacity: null } });"#,
        r#"config({ shell: { program: null } });"#,
        r#"keymap.set("n", "a", "x", { nowait: null });"#,
        r#"keymap.set("n", "a", action.newTab(null));"#,
        r#"keymap.set("n", "a", action.setCursorColor(null));"#,
        r#"keymap.set("n", "a", action.closePane(null));"#,
        r#"keymap.set("n", "a", action.activateKeyTable("resize", null));"#,
        r#"keymap.set("resize", "q", "x"); keymap.set("n", "a", action.activateKeyTable("resize", null));"#,
        r#"keymap.set("n", "a", action.sendText(null));"#,
    ] {
        assert!(evaluate(path, &ts(source)).is_err(), "{source}");
    }
    let cfg = evaluate(
        path,
        &ts(r#"
config({ font: { size: undefined }, window: { opacity: undefined } });
keymap.set("n", "a", action.newTab(undefined));
keymap.set("n", "b", action.setCursorColor(undefined));
keymap.set("n", "c", action.closePane(undefined));
keymap.set("n", "d", action.activateKeyTable("resize", undefined));
keymap.set("resize", "q", "x");
"#),
    )
    .unwrap();
    assert_eq!(cfg.font_size, 11.);
    assert_eq!(cfg.window_background_opacity, None);

    let cfg = evaluate(
        path,
        &ts(r#"
on("commandFinished", () => null);
keymap.set("n", "n", () => null);
"#),
    )
    .unwrap();
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 5,
            event: ShellEvent::CommandFinished { exit_code: 0 },
        },
        &UserVars::default(),
    );
    let error = outcome.error.expect("null event result");
    assert!(format!("{error:#}").contains("null"), "{error:#}");
    let error = cfg
        .shell_handlers
        .key(key_index(&cfg, b'n'), 5, &UserVars::default())
        .err()
        .expect("null key result");
    assert!(format!("{error:#}").contains("null"), "{error:#}");
}

#[test]
fn action_factories_are_bounded_and_release_actions_after_each_call() {
    let cfg = evaluate(
        Path::new("bounded.ts"),
        &ts(r#"
keymap.set("n", "a", () => action.newTab());
keymap.set("n", "b", () => {
  let result = action.newTab();
  for (let i = 0; i < 2000; i++) result = action.newTab();
  return result;
});
keymap.set("n", "c", () => action.sendText("x".repeat(1024 * 1024 + 1)));
"#),
    )
    .unwrap();
    let baseline = action_count(&cfg);
    let vars = UserVars::default();
    let index = key_index(&cfg, b'a');
    for _ in 0..10_000 {
        let result = cfg.shell_handlers.key(index, 5, &vars).unwrap();
        assert!(matches!(result, KeyResult::Action(Action::SpawnTab)));
    }
    assert_eq!(action_count(&cfg), baseline);

    let error = cfg
        .shell_handlers
        .key(key_index(&cfg, b'b'), 5, &vars)
        .err()
        .expect("action count limit");
    assert!(
        format!("{error:#}").contains("too many actions"),
        "{error:#}"
    );
    assert_eq!(action_count(&cfg), baseline);

    let error = cfg
        .shell_handlers
        .key(key_index(&cfg, b'c'), 5, &vars)
        .err()
        .expect("action text limit");
    assert!(format!("{error:#}").contains("too much text"), "{error:#}");
    assert_eq!(action_count(&cfg), baseline);
}

#[test]
fn action_from_a_previous_callback_is_rejected_as_expired() {
    let cfg = evaluate(
        Path::new("expired.ts"),
        &ts(r#"
let saved = undefined;
keymap.set("n", "a", () => {
  saved = action.newTab();
  return action.search();
});
keymap.set("n", "b", () => {
  action.showLauncher();
  return saved;
});
keymap.set("n", "c", () => action.showLauncher());
"#),
    )
    .unwrap();
    let vars = UserVars::default();
    assert!(matches!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'a'), 5, &vars)
            .unwrap(),
        KeyResult::Action(Action::Search)
    ));
    let error = cfg
        .shell_handlers
        .key(key_index(&cfg, b'b'), 5, &vars)
        .err()
        .expect("expired action");
    assert!(format!("{error:#}").contains("expired action"), "{error:#}");
    assert!(matches!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'c'), 5, &vars)
            .unwrap(),
        KeyResult::Action(Action::ShowLauncher)
    ));
}

#[test]
fn callback_results_only_accept_undefined_strings_and_action_ids() {
    let cfg = evaluate(
        Path::new("results.ts"),
        &ts(r#"
keymap.set("n", "a", () => ({ kind: "KeyCallback", value: 0, huge: new Array(1000000).fill(0) }));
keymap.set("n", "b", () => 1);
keymap.set("n", "c", () => "pass");
keymap.set("n", "d", () => undefined);
keymap.set("n", "e", () => {
  const result = action.newTab();
  result.extra = new Array(1000000).fill(0);
  return result;
});
"#),
    )
    .unwrap();
    let vars = UserVars::default();
    for key in *b"ab" {
        let error = cfg
            .shell_handlers
            .key(key_index(&cfg, key), 5, &vars)
            .err()
            .expect("rejected result");
        assert!(
            format!("{error:#}").contains("expected a laztty action"),
            "{error:#}"
        );
    }
    assert!(matches!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'c'), 5, &vars)
            .unwrap(),
        KeyResult::Pass
    ));
    assert!(matches!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'd'), 5, &vars)
            .unwrap(),
        KeyResult::Consumed
    ));
    assert!(matches!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'e'), 5, &vars)
            .unwrap(),
        KeyResult::Action(Action::SpawnTab)
    ));
}

#[test]
fn keymap_modes_are_limited_before_allocating_sparse_arrays() {
    let path = Path::new("modes.ts");
    for source in [
        r#"keymap.set(new Array(1000000), "x", "y");"#,
        r#"keymap.set(new Array(65).fill("m"), "x", "y");"#,
    ] {
        let error = evaluate(path, &ts(source)).err().expect(source);
        assert!(
            format!("{error:#}").contains("too many modes"),
            "{source}: {error:#}"
        );
    }
    let source = ts(
        r#"const modes = []; for (let i = 0; i < 64; i++) modes.push("m" + i); keymap.set(modes, "x", "y");"#,
    );
    assert!(evaluate(path, &source).is_ok());
}

#[test]
fn duplicate_unique_binding_does_not_register_a_key_function() {
    let cfg = evaluate(
        Path::new("unique.ts"),
        &ts(r#"
keymap.set("n", "a", action.newTab());
try {
  keymap.set("n", "a", () => action.search(), { unique: true });
} catch (error) {}
keymap.set("n", "b", () => action.showLauncher());
"#),
    )
    .unwrap();
    let handlers = cfg.shell_handlers.0.as_ref().expect("runtime");
    assert_eq!(
        handlers.borrow().loaded.state.borrow().key_callbacks.len(),
        1
    );
    assert!(matches!(
        cfg.keymap.lookup(u16::from(b'A'), Default::default()),
        Some(Action::SpawnTab)
    ));
    assert!(matches!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'b'), 5, &UserVars::default())
            .unwrap(),
        KeyResult::Action(Action::ShowLauncher)
    ));
}

#[test]
fn event_handlers_receive_selected_pane_user_vars() {
    let cfg = evaluate(
        Path::new("vars.ts"),
        &ts(r#"
config({ script: { timeLimit: 1000 } });
on("userVarChanged", (event) => {
  if (event.pane.userVars.IS_NVIM !== "true") throw new Error("user vars");
  if (event.name !== "laztty_cmd" || event.value !== "split-right") throw new Error("fields");
  return action.splitPane("right");
});
"#),
    )
    .unwrap();
    let vars = UserVars::from_entries([("IS_NVIM".into(), "true".into())]).unwrap();
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 9,
            event: ShellEvent::UserVarSet {
                name: "laztty_cmd".into(),
                value: "split-right".into(),
            },
        },
        &vars,
    );
    assert!(
        outcome.error.is_none(),
        "{:?}",
        outcome.error.map(|e| format!("{e:#}"))
    );
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::SplitPane(laztty_session::Direction::Right)]
    ));
}

#[test]
fn event_actions_before_a_failing_handler_are_preserved() {
    let cfg = evaluate(
        Path::new("partial.ts"),
        &ts(r#"
config({ script: { timeLimit: 1000 } });
on("commandFinished", () => action.newTab());
on("commandFinished", () => { throw new Error("boom"); });
on("commandFinished", () => action.search());
"#),
    )
    .unwrap();
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 5,
            event: ShellEvent::CommandFinished { exit_code: 1 },
        },
        &UserVars::default(),
    );
    assert!(matches!(outcome.actions.as_slice(), [Action::SpawnTab]));
    let error = outcome.error.expect("handler error");
    assert!(format!("{error:#}").contains("boom"), "{error:#}");
}

#[test]
fn event_handler_can_unsubscribe_itself_and_later_handlers() {
    let cfg = evaluate(
        Path::new("unsubscribe.ts"),
        &ts(r#"
config({ script: { timeLimit: 1000 } });
let offFirst = () => {};
let offSecond = () => {};
offFirst = on("commandFinished", () => {
  offFirst();
  offSecond();
  return action.newTab();
});
offSecond = on("commandFinished", () => action.search());
on("commandFinished", () => action.showLauncher());
"#),
    )
    .unwrap();
    let event = PaneEvent {
        pane_id: 5,
        event: ShellEvent::CommandFinished { exit_code: 0 },
    };
    let vars = UserVars::default();
    let outcome = cfg.shell_handlers.dispatch(&event, &vars);
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.actions.as_slice(),
        [Action::SpawnTab, Action::ShowLauncher]
    ));
    let outcome = cfg.shell_handlers.dispatch(&event, &vars);
    assert!(outcome.error.is_none());
    assert!(matches!(outcome.actions.as_slice(), [Action::ShowLauncher]));
}

#[test]
fn resume_callback_timeout_recovers_for_the_next_pane() {
    let mut cfg = evaluate(
        Path::new("resume.ts"),
        &ts(r#"
config({ shell: { resume: (p) => {
  if (p.executable.includes("slow")) while (true) {}
  return "skip";
} } });
"#),
    )
    .unwrap();
    let mut review = cfg.shell_handlers.take_resume_review().unwrap();
    let prompt = |pane, image: &str| ProgramPrompt {
        id: pane,
        pane,
        layout: 1,
        image: Some(image.into()),
        argv: vec!["editor".into()],
        cwd: r"C:\Work".into(),
        source: "not exposed".into(),
        reason: None,
        job: true,
        policy_eligible: true,
    };
    assert_eq!(
        review.decide(&prompt(21, r"C:\Apps\slow.exe")),
        crate::config::ResumeChoice::Ask
    );
    assert_eq!(
        review.decide(&prompt(22, r"C:\Apps\fast.exe")),
        crate::config::ResumeChoice::Skip
    );
}

#[test]
fn configuration_files_and_imports_enforce_size_and_count_limits() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let huge_source = format!(
        "import {{ config }} from \"laztty\";\nconfig({{}});\n//{}",
        "x".repeat(1024 * 1024)
    );
    let error = evaluate(&entry, &huge_source).err().unwrap();
    assert!(format!("{error:#}").contains("exceeds 1 MiB"), "{error:#}");

    let big = dir.path().join("big.ts");
    std::fs::write(
        &big,
        format!("export const x = \"{}\";", "a".repeat(1024 * 1024)),
    )
    .unwrap();
    let error = evaluate(&entry, &ts(r#"import { x } from "./big";"#))
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("exceeds 1 MiB"), "{error:#}");

    let mut imports = String::new();
    for index in 0..256 {
        let name = format!("m{index}.ts");
        std::fs::write(
            dir.path().join(&name),
            format!("export const v{index} = {index};"),
        )
        .unwrap();
        imports.push_str(&format!("import {{ v{index} }} from \"./m{index}\";\n"));
    }
    let error = evaluate(&entry, &ts(&imports)).err().unwrap();
    assert!(format!("{error:#}").contains("256 files"), "{error:#}");
}

#[test]
fn imported_modules_are_evaluated_from_the_entry_folder() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    std::fs::write(
        dir.path().join("a.ts"),
        "import { b } from \"./b\";\nexport const a = b + 1;",
    )
    .unwrap();
    std::fs::write(dir.path().join("b.ts"), "export const b = 41;").unwrap();
    let cfg = evaluate(&entry, &ts(r#"import { a } from "./a";"#));
    assert!(cfg.is_ok(), "{:?}", cfg.err().map(|e| format!("{e:#}")));
}

#[test]
fn equivalent_imports_from_another_folder_evaluate_a_module_once() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let parts = dir.path().join("parts");
    std::fs::create_dir_all(&parts).unwrap();
    std::fs::write(
        dir.path().join("colors.ts"),
        r#"import { keymap } from "laztty";
keymap.set("n", "c", () => {});
export const size = 14;"#,
    )
    .unwrap();
    std::fs::write(
        parts.join("theme.ts"),
        "import { size } from \"../colors\";\nexport const themeSize = size + 1;",
    )
    .unwrap();
    let source = ts(r#"
import { size } from "./colors";
import { themeSize } from "./parts/theme";
config({ font: { size: size + themeSize } });
"#);
    let cfg = evaluate(&entry, &source);
    let cfg = cfg.unwrap_or_else(|error| panic!("{error:#}"));
    assert_eq!(cfg.font_size, 29.);
}

#[test]
fn import_cycles_are_rejected_instead_of_looping() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    std::fs::write(
        dir.path().join("a.ts"),
        "import { b } from \"./b\";\nexport const a = 1;\nexport const ab = b;",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.ts"),
        "import { a } from \"./a\";\nexport const b = a + 1;",
    )
    .unwrap();
    let error = evaluate(&entry, &ts(r#"import { ab } from "./a";"#))
        .err()
        .expect("module cycles must be rejected rather than loop");
    let message = format!("{error:#}");
    assert!(message.contains("cycle"), "{message}");
}

#[test]
fn rebuild_failure_returns_an_error_without_calling_the_old_vm() {
    let valid = Sources::new()
        .with(
            "laztty.ts",
            "import { action, keymap } from \"laztty\";\nkeymap.set(\"n\", \"a\", () => action.newTab());\n",
        )
        .entry("laztty.ts");
    let (loaded, _) = build_loaded(valid, None).unwrap();
    let invalid = Sources::new()
        .with("laztty.ts", "const = ;")
        .entry("laztty.ts");
    let runtime = Runtime {
        sources: invalid,
        loaded,
        needs_rebuild: true,
        rebuild_failures: 0,
        resume_taken: false,
        started: Instant::now(),
        waker: None,
        clock: budget::thread_cpu,
    };
    let handlers = ShellHandlers::new(runtime);
    for _ in 0..3 {
        let error = handlers
            .key(0, 5, &UserVars::default())
            .err()
            .expect("rebuild must fail");
        let message = format!("{error:#}");
        assert!(
            message.contains("TypeScript key function") && message.contains("laztty.ts"),
            "{message}"
        );
    }
    let error = handlers
        .key(0, 5, &UserVars::default())
        .err()
        .expect("repeated rebuild failures must stop");
    assert!(format!("{error:#}").contains("failed 3 times"), "{error:#}");
}

#[test]
fn script_state_events_and_run_use_the_live_view_and_ordered_actions() {
    use std::collections::BTreeMap;
    let source = ts(r#"
import { tabs, panes, session, window } from "laztty";
import { DefaultSidebar, TabList } from "laztty/defaults";
let checks = 0;
config({ sidebar: { width: 18, render: DefaultSidebar } });
if (typeof TabList !== "function") throw new Error("TabList");
if (typeof DefaultSidebar !== "function") throw new Error("DefaultSidebar");
if (typeof setTimeout !== "function" || typeof setInterval !== "function") throw new Error("timers");
if (tabs.list().length !== 0) throw new Error("initially empty");
on("focusChanged", (event) => {
  checks += 1;
  if (event.focused !== true) throw new Error("focused");
  if (session.name !== "work") throw new Error("session " + session.name);
  if (window.focused !== true || window.cols !== 100 || window.rows !== 30) throw new Error("window");
  const list = tabs.list();
  if (list.length !== 2) throw new Error("tabs");
  if (list[0].id !== 7 || list[0].index !== 0 || !list[0].active || list[0].title !== "shell") throw new Error("tab0");
  if (list[1].status !== "Working 41%") throw new Error("status");
  if (!list[1].progress || list[1].progress.state !== "normal" || list[1].progress.percent !== 41) throw new Error("progress");
  if (list[1].sshHost !== "lab") throw new Error("ssh");
  const pane = panes.active();
  if (!pane || pane.id !== 3 || pane.title !== "shell" || pane.cwd !== "C:/work" || pane.program !== "nu" || pane.userVars.IS_NVIM !== "true") throw new Error("pane");
  list[0].activate();
  run(action.search());
  list[1].close({ confirm: false });
  return action.newTab();
});
on("tabsChanged", (event) => {
  if (event.tabs.length !== 2 || event.tabs[0].activate === undefined) throw new Error("tabs event");
  return action.showLauncher();
});
"#);
    let cfg = evaluate(Path::new("laztty.ts"), &source).unwrap();
    assert_eq!(cfg.sidebar_width, Some(18));
    assert!(cfg.shell_handlers.sidebar_render().is_some());
    let mut view = ScriptView {
        session_name: "work".into(),
        tabs: vec![
            ScriptTab {
                id: 7,
                index: 0,
                active: true,
                title: "shell".into(),
                cwd: "C:/work".into(),
                program: "nu".into(),
                ssh_host: None,
                status: None,
                progress: None,
            },
            ScriptTab {
                id: 8,
                index: 1,
                active: false,
                title: "lab".into(),
                cwd: "C:/other".into(),
                program: "ssh".into(),
                ssh_host: Some("lab".into()),
                status: Some("Working 41%".into()),
                progress: Some(ScriptProgress {
                    state: "normal",
                    percent: Some(41),
                }),
            },
        ],
        active_tab: Some(0),
        active_pane: Some(ScriptPane {
            id: 3,
            title: "shell".into(),
            cwd: "C:/work".into(),
            program: "nu".into(),
            ssh_host: None,
            user_vars: BTreeMap::from([("IS_NVIM".into(), "true".into())]),
        }),
        focused: true,
        cols: 100,
        rows: 30,
    };
    // First sync fakes the focus change from the default focused=false.
    cfg.shell_handlers.set_view(view.clone());
    let outcome = cfg.shell_handlers.dispatch_focus_changed(true);
    assert!(
        outcome.error.is_none(),
        "{:?}",
        outcome.error.map(|e| format!("{e:#}"))
    );
    assert!(matches!(
        outcome.actions.as_slice(),
        [
            Action::ActivateTabById(7),
            Action::Search,
            Action::CloseTabById {
                id: 8,
                confirm: false
            },
            Action::SpawnTab
        ]
    ));
    let outcome = cfg.shell_handlers.dispatch_tabs_changed();
    assert!(
        outcome.error.is_none(),
        "{:?}",
        outcome.error.map(|e| format!("{e:#}"))
    );
    assert!(matches!(outcome.actions.as_slice(), [Action::ShowLauncher]));
    view.focused = false;
    cfg.shell_handlers.set_view(view);
}

#[test]
fn run_is_rejected_while_loading_the_configuration() {
    let source = ts("run(action.newTab());");
    let error = evaluate(Path::new("loading.ts"), &source).err().unwrap();
    let message = format!("{error:#}");
    assert!(message.contains("loading"), "{message}");
}

#[test]
fn exec_resolves_output_code_rejects_missing_and_times_out() {
    use std::time::Instant;
    let source = ts(r#"
import { exec } from "laztty";
let output = "pending";
export function result() { return output; }
exec(["cmd.exe", "/d", "/c", "echo hello & echo err 1>&2 & exit /b 3"]).then(
  (r) => { output = r.code + "|" + r.stdout.trim() + "|" + r.stderr.trim(); },
  (e) => { output = "rejected:" + e; },
);
"#);
    let cfg = evaluate(Path::new("exec.ts"), &source).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cfg.shell_handlers.poll(Instant::now());
        let runtime = cfg.shell_handlers.0.as_ref().unwrap();
        let runtime = runtime.borrow();
        let value = runtime.loaded.script.query("result", []).unwrap();
        if let Some(text) = value.as_str()
            && text != "pending"
        {
            assert!(text.starts_with("3|hello|err"), "{text}");
            break;
        }
        assert!(Instant::now() < deadline, "exec timed out in test");
        std::thread::sleep(Duration::from_millis(10));
    }

    for (source, expected) in [
        (
            ts(r#"
import { exec } from "laztty";
let output = "pending";
export function result() { return output; }
exec(["definitely-missing-laztty-command.exe"]).catch((e) => { output = "missing:" + e; });
"#),
            "missing:",
        ),
        (
            ts(r#"
import { exec } from "laztty";
let output = "pending";
export function result() { return output; }
exec(["cmd.exe", "/d", "/c", "ping -n 6 127.0.0.1 >nul"], { timeout: 100 }).catch((e) => { output = "timeout:" + e; });
"#),
            "timeout:",
        ),
    ] {
        let cfg = evaluate(Path::new("exec-fail.ts"), &source).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cfg.shell_handlers.poll(Instant::now());
            let runtime = cfg.shell_handlers.0.as_ref().unwrap();
            let runtime = runtime.borrow();
            let value = runtime.loaded.script.query("result", []).unwrap();
            if let Some(text) = value.as_str()
                && text != "pending"
            {
                assert!(text.contains(expected), "{text}");
                assert!(
                    text.contains("timed out") || text.contains("missing"),
                    "{text}"
                );
                break;
            }
            assert!(Instant::now() < deadline, "loop timed out in test");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn timers_advance_from_poll_and_clear_their_deadline() {
    let source = ts(r#"
let output = "";
export function result() { return output; }
setTimeout(() => { output = "timeout"; }, 20);
const id = setInterval(() => { clearInterval(id); }, 10000);
"#);
    let cfg = evaluate(Path::new("timers.ts"), &source).unwrap();
    assert!(cfg.shell_handlers.deadline().is_some());
    std::thread::sleep(Duration::from_millis(35));
    let outcome = cfg.shell_handlers.poll(Instant::now());
    assert!(
        outcome.error.is_none(),
        "{:?}",
        outcome.error.map(|e| format!("{e:#}"))
    );
    assert!(outcome.entered);
    let runtime = cfg.shell_handlers.0.as_ref().unwrap();
    let value = runtime.borrow().loaded.script.query("result", []).unwrap();
    assert_eq!(value.as_str(), Some("timeout"));
    assert!(cfg.shell_handlers.deadline().is_some());
    cfg.shell_handlers
        .poll(Instant::now() + Duration::from_secs(20));
    assert!(cfg.shell_handlers.deadline().is_none());
}

#[test]
fn deadline_is_absent_while_a_rebuild_is_pending_or_non_finite() {
    let now = Instant::now();
    assert_eq!(
        deadline_from(now, 0.5),
        Some(now + Duration::from_millis(500))
    );
    assert_eq!(deadline_from(now, -1.0), Some(now));
    assert_eq!(deadline_from(now, f64::NAN), None);
    assert_eq!(deadline_from(now, f64::INFINITY), None);
}

#[test]
fn fatal_timer_callback_clears_the_deadline_until_rebuild() {
    let source = ts(r#"
setTimeout(() => { while (true) {} }, 5);
"#);
    let cfg = evaluate(Path::new("fatal-timer.ts"), &source).unwrap();
    assert!(cfg.shell_handlers.deadline().is_some());
    std::thread::sleep(Duration::from_millis(15));
    let outcome = cfg.shell_handlers.poll(Instant::now());
    assert!(outcome.error.is_some());
    assert!(
        cfg.shell_handlers.deadline().is_none(),
        "a dead VM must not keep returning its old deadline"
    );
}

#[test]
fn sidebar_render_returns_ui_and_reports_render_errors() {
    let source = ts(r#"
import { DefaultSidebar } from "laztty/defaults";
config({ sidebar: { render: DefaultSidebar } });
"#);
    let cfg = evaluate(Path::new("sidebar.tsx"), &source).unwrap();
    for _ in 0..2 {
        let rendered = cfg.shell_handlers.render_sidebar();
        assert!(rendered.error.is_none(), "{:?}", rendered.error);
        assert!(rendered.el.is_some());
    }
    let broken = ts(r#"
config({ sidebar: { render: () => { throw new Error("boom"); } } });
"#);
    let cfg = evaluate(Path::new("broken-sidebar.tsx"), &broken).unwrap();
    let rendered = cfg.shell_handlers.render_sidebar();
    let message = rendered.error.unwrap();
    assert!(message.contains("boom"), "{message}");
    assert!(message.contains("broken-sidebar.tsx:"), "{message}");
    assert!(!rendered.fatal);
}

#[test]
fn sidebar_media_imports_are_values_and_watchable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.tsx");
    let svg = dir.path().join("icon.svg");
    let png = dir.path().join("image.png");
    std::fs::write(&svg, "<svg>\"'</svg>").unwrap();
    std::fs::write(&png, [0, 255, 1]).unwrap();
    let source = r#"
import logo from "./icon.svg";
import picture from "./image.png";
import { config } from "laztty";
if (logo !== "<svg>\"'</svg>" || picture !== "data:image/png;base64,AP8B") throw Error("incorrect import");
config({sidebar:{render:()=> <text>ok</text>}});
"#;
    let cfg = evaluate(&path, source).unwrap();
    assert!(cfg.shell_handlers.render_sidebar().error.is_none());
    let paths = super::load::recovery_watch_paths(&path, source);
    assert!(paths.contains(&svg) && paths.contains(&png));
}

#[test]
fn sidebar_configuration_validates_width_and_render_function() {
    let path = Path::new("sidebar-config.tsx");
    let cfg = evaluate(
        path,
        &ts(r#"config({ sidebar: { width: 20, render: () => <col /> } });"#),
    )
    .unwrap();
    assert_eq!(cfg.sidebar_width, Some(20));
    let cfg = evaluate(
        path,
        &ts(r#"config({ sidebar: { width: 8, render: () => <col /> } });"#),
    )
    .unwrap();
    assert_eq!(cfg.sidebar_width, Some(8));
    let cfg = evaluate(
        path,
        &ts(r#"config({ sidebar: { render: () => <col /> } });"#),
    )
    .unwrap();
    assert_eq!(cfg.sidebar_width, Some(24));
    for (source, expected) in [
        (
            r#"config({ sidebar: { width: 0, render: () => <col /> } });"#,
            "sidebar.width",
        ),
        (
            r#"config({ sidebar: { width: 7, render: () => <col /> } });"#,
            "sidebar.width",
        ),
        (
            r#"config({ sidebar: { width: 65536, render: () => <col /> } });"#,
            "sidebar.width",
        ),
        (
            r#"config({ sidebar: { width: 1.5, render: () => <col /> } });"#,
            "sidebar.width",
        ),
        (r#"config({ sidebar: { width: 20 } });"#, "sidebar.render"),
        (
            r#"config({ sidebar: { width: 20, render: 1 } });"#,
            "sidebar.render",
        ),
    ] {
        let error = evaluate(path, &ts(source)).err().expect(source);
        let message = format!("{error:#}");
        assert!(message.contains(expected), "{source}: {message}");
        if source.contains("width: 7") {
            assert!(message.contains("sidebar-config.tsx:"), "{message}");
        }
    }
    let cfg = evaluate(Path::new("laztty.ts"), &ts("")).unwrap();
    assert_eq!(cfg.sidebar_width, None);
}

#[test]
fn key_and_event_pane_matches_panes_active_shape() {
    use std::collections::BTreeMap;
    let cfg = evaluate(
        Path::new("pane-shape.ts"),
        &ts(r#"
import { panes } from "laztty";
on("userVarChanged", (event) => {
  const active = panes.active();
  for (const key of ["id", "title", "cwd", "program", "sshHost"]) {
    if (event.pane[key] !== active[key]) throw new Error("event pane shape " + key);
  }
  if (Object.keys(active).length !== Object.keys(event.pane).length) throw new Error("field count");
  if (event.pane.userVars.X !== active.userVars.X) throw new Error("userVars");
  return action.search();
});
keymap.set("n", "a", (event) => {
  if (event.pane.id !== 9 || event.pane.title !== "shell" || event.pane.cwd !== "C:/work"
      || event.pane.program !== "nu" || event.pane.sshHost !== "lab" || event.pane.userVars.X !== "1") {
    throw new Error("key pane shape");
  }
  return action.showLauncher();
});
"#),
    )
    .unwrap();
    let view = ScriptView {
        session_name: "s".into(),
        tabs: Vec::new(),
        active_tab: None,
        active_pane: Some(ScriptPane {
            id: 9,
            title: "shell".into(),
            cwd: "C:/work".into(),
            program: "nu".into(),
            ssh_host: Some("lab".into()),
            user_vars: BTreeMap::from([("X".into(), "1".into())]),
        }),
        focused: true,
        cols: 80,
        rows: 25,
    };
    cfg.shell_handlers.set_view(view);
    let vars = UserVars::from_entries([("X".into(), "1".into())]).unwrap();
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 9,
            event: ShellEvent::UserVarSet {
                name: "X".into(),
                value: "1".into(),
            },
        },
        &vars,
    );
    assert!(
        outcome.error.is_none(),
        "{:?}",
        outcome.error.map(|e| format!("{e:#}"))
    );
    assert!(matches!(outcome.actions.as_slice(), [Action::Search]));
    let index = key_index(&cfg, b'a');
    let result = cfg.shell_handlers.key(index, 9, &vars).unwrap();
    assert!(matches!(result, KeyResult::Action(Action::ShowLauncher)));
}

fn measure_loop(iterations: u64) -> Option<Duration> {
    let source = ts(&format!(
        r#"
config({{ script: {{ timeLimit: 1000 }} }});
keymap.set("n", "a", () => {{ let total = 0; for (let i = 0; i < {iterations}; i++) total += i; return action.newTab(); }});
"#
    ));
    let cfg = evaluate(Path::new("calibrate.ts"), &source).unwrap();
    let start = Instant::now();
    let result = cfg
        .shell_handlers
        .key(key_index(&cfg, b'a'), 5, &UserVars::default());
    let elapsed = start.elapsed();
    result.ok().map(|_| elapsed)
}

#[expect(clippy::cast_sign_loss, reason = "calibration ratio is positive")]
fn busy_loop_count(target: Duration) -> u64 {
    let _ = measure_loop(0);
    let base = measure_loop(0).unwrap().min(measure_loop(0).unwrap());
    let mut count = 10_000u64;
    for _ in 0..8 {
        match measure_loop(count) {
            Some(elapsed) => {
                let elapsed = elapsed.saturating_sub(base);
                if elapsed >= target.mul_f64(0.8) && elapsed <= target.mul_f64(1.5) {
                    return count;
                }
                let ratio = target.as_secs_f64() / elapsed.as_secs_f64().max(1e-9);
                let next = ((count as f64) * ratio).ceil() as u64;
                if next == count {
                    return count;
                }
                count = next.clamp(1_000, 100_000_000);
            }
            None => {
                count /= 2;
                if count < 1_000 {
                    return count;
                }
            }
        }
    }
    count
}

fn busy_loop_body(count: u64) -> String {
    format!("let total = 0; for (let i = 0; i < {count}; i++) total += i;")
}

#[test]
fn script_time_limit_defaults_to_10ms() {
    let count = busy_loop_count(Duration::from_millis(150));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"keymap.set("n", "a", () => {{ {body} return action.newTab(); }});"#
    ));
    let cfg = evaluate(Path::new("limit-default.ts"), &source).unwrap();
    let error = cfg
        .shell_handlers
        .key(key_index(&cfg, b'a'), 5, &UserVars::default())
        .err()
        .expect("default limit must stop a 60 ms callback");
    assert!(format!("{error:#}").contains("timed out"), "{error:#}");
}

#[test]
fn script_time_limit_allows_longer_callbacks() {
    let count = busy_loop_count(Duration::from_millis(60));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
config({{ script: {{ timeLimit: 1000 }} }});
keymap.set("n", "a", () => {{ {body} return action.newTab(); }});
"#
    ));
    let cfg = evaluate(Path::new("limit-1000.ts"), &source).unwrap();
    let result = cfg
        .shell_handlers
        .key(key_index(&cfg, b'a'), 5, &UserVars::default())
        .unwrap();
    assert!(matches!(result, KeyResult::Action(Action::SpawnTab)));
}

#[test]
fn script_time_limit_lower_stops_callbacks() {
    let count = busy_loop_count(Duration::from_millis(80));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
config({{ script: {{ timeLimit: 5 }} }});
keymap.set("n", "a", () => {{ {body} return action.newTab(); }});
"#
    ));
    let cfg = evaluate(Path::new("limit-5.ts"), &source).unwrap();
    let error = cfg
        .shell_handlers
        .key(key_index(&cfg, b'a'), 5, &UserVars::default())
        .err()
        .expect("5 ms limit must stop an 80 ms callback");
    assert!(format!("{error:#}").contains("timed out"), "{error:#}");
}

#[test]
fn script_time_limit_accepts_minimum_5ms() {
    let source = ts(r#"config({ script: { timeLimit: 5 } });"#);
    let cfg = evaluate(Path::new("limit-min.ts"), &source).unwrap();
    assert_eq!(cfg.font_size, 11.0);
}

#[test]
fn script_time_limit_rejects_out_of_range_with_line_number() {
    for value in ["4", "1001", "1.5", "\"100\""] {
        let source = format!(
            "import {{ config }} from \"laztty\";\nconfig({{\n  script: {{ timeLimit: {value} }},\n}});\n"
        );
        let error = evaluate(Path::new("limit-range.ts"), &source)
            .err()
            .unwrap_or_else(|| panic!("{value} must be rejected"));
        let message = format!("{error:#}");
        assert!(message.contains("script.timeLimit"), "{value}: {message}");
        assert!(message.contains("limit-range.ts:2"), "{value}: {message}");
    }
}

#[test]
fn script_time_limit_applies_to_configuration_loading() {
    let count = busy_loop_count(Duration::from_millis(150));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
config({{ script: {{ timeLimit: 1000 }} }});
{body}
"#
    ));
    let cfg = evaluate(Path::new("limit-load.ts"), &source);
    assert!(cfg.is_ok(), "{:?}", cfg.err().map(|e| format!("{e:#}")));
}

#[test]
fn script_loading_retries_at_500ms_and_warns() {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer_logs = Arc::clone(&logs);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || SharedWriter(Arc::clone(&writer_logs)))
        .finish();
    let count = busy_loop_count(Duration::from_millis(150));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
config({{ font: {{ size: 15 }} }});
{body}
"#
    ));
    tracing::subscriber::with_default(subscriber, || {
        let cfg = evaluate(Path::new("limit-retry.ts"), &source).unwrap();
        assert_eq!(cfg.font_size, 15.0);
    });
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("exceeded script.timeLimit"),
        "missing warning: {logs:?}"
    );
}

fn capture_logs(f: impl FnOnce()) -> String {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer_logs = Arc::clone(&logs);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || SharedWriter(Arc::clone(&writer_logs)))
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    String::from_utf8(logs.lock().unwrap().clone()).unwrap()
}

#[test]
fn configured_time_limit_loads_without_retry_warning() {
    let count = busy_loop_count(Duration::from_millis(60));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
config({{ script: {{ timeLimit: 1000 }} }});
{body}
"#
    ));
    let logs = capture_logs(|| {
        let cfg = evaluate(Path::new("limit-configured.ts"), &source).unwrap();
        assert_eq!(cfg.font_size, 11.0);
    });
    assert!(
        !logs.contains("exceeded script.timeLimit"),
        "a configured larger limit must load normally without a warning: {logs:?}"
    );
}

#[test]
fn larger_time_limit_read_during_retry_rebuilds_with_that_limit() {
    let preamble = busy_loop_body(busy_loop_count(Duration::from_millis(30)));
    let heavy = busy_loop_body(busy_loop_count(Duration::from_millis(550)));
    let source = ts(&format!(
        r#"
{{ {preamble} }}
config({{ script: {{ timeLimit: 1000 }} }});
{{ {heavy} }}
"#
    ));
    let logs = capture_logs(|| {
        let cfg = evaluate(Path::new("limit-retry-read.ts"), &source).unwrap();
        assert_eq!(cfg.font_size, 11.0);
    });
    assert!(
        !logs.contains("loaded with 500 ms"),
        "the configured limit must be applied after it is first read in the 500 ms retry: {logs:?}"
    );
}

#[test]
fn timed_out_limit_is_not_evaluated_again_after_the_retry() {
    assert_eq!(retry_configured_limit(100, 500, Some(100)), None);
    assert_eq!(retry_configured_limit(10, 500, Some(100)), Some(100));
    assert_eq!(retry_configured_limit(100, 500, Some(200)), Some(200));
    assert_eq!(retry_configured_limit(100, 500, Some(500)), None);
    assert_eq!(retry_configured_limit(100, 500, Some(10)), None);
}

#[test]
fn retry_warning_reports_the_effective_time_limit() {
    let preamble = busy_loop_body(busy_loop_count(Duration::from_millis(120)));
    let source = ts(&format!(
        r#"
{{ {preamble} }}
config({{ script: {{ timeLimit: 5 }} }});
"#
    ));
    let logs = capture_logs(|| {
        evaluate(Path::new("limit-warning.ts"), &source).unwrap();
    });
    assert!(
        logs.contains("exceeded script.timeLimit (5 ms); loaded with 500 ms"),
        "warning must report the limit read by the retry: {logs:?}"
    );
}

#[test]
fn take_ui_fatal_does_not_repeat_after_poll_requests_a_rebuild() {
    let source = ts("setTimeout(() => { while (true) {} }, 5);");
    let cfg = evaluate(Path::new("ui-fatal-poll.ts"), &source).unwrap();
    std::thread::sleep(Duration::from_millis(15));
    let outcome = cfg.shell_handlers.poll(Instant::now());
    assert!(outcome.error.is_some());
    assert!(
        !cfg.shell_handlers.take_ui_fatal(),
        "a poll-reported fatal must not be reported again as a UI fatal"
    );
}

#[test]
fn script_time_limit_timeout_suggests_raising_it() {
    let source = ts("while (true) {}");
    let error = evaluate(Path::new("limit-hint.ts"), &source)
        .err()
        .expect("default limit must stop heavy loading");
    let message = format!("{error:#}");
    assert!(message.contains("timed out"), "{message}");
    assert!(message.contains("raise script.timeLimit"), "{message}");
}

#[test]
fn script_time_limit_discarded_evaluations_have_no_side_effects() {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writer_logs = Arc::clone(&logs);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || SharedWriter(Arc::clone(&writer_logs)))
        .finish();
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("exec-count.txt");
    let command = format!("echo x>>{}", marker.display());
    let command_js = serde_json::to_string(&command).unwrap();
    let source = ts(&format!(
        r#"
import {{ exec }} from "laztty";
config({{ script: {{ timeLimit: 1000 }} }});
console.log("top-level-console-once");
setTimeout(() => console.log("top-level-timer-once"), 0);
exec(["cmd.exe", "/d", "/c", {command_js}]).catch(() => {{}});
"#
    ));
    tracing::subscriber::with_default(subscriber, || {
        let cfg = evaluate(Path::new("limit-side-effects.ts"), &source).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "exec did not run");
            cfg.shell_handlers.poll(Instant::now());
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        cfg.shell_handlers.poll(Instant::now());
    });
    let text = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(text.lines().count(), 1, "{text:?}");
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert_eq!(
        logs.matches("top-level-console-once").count(),
        1,
        "{logs:?}"
    );
    assert_eq!(logs.matches("top-level-timer-once").count(), 1, "{logs:?}");
}

#[test]
fn script_time_limit_survives_vm_rebuild() {
    let count = busy_loop_count(Duration::from_millis(150));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
config({{ script: {{ timeLimit: 1000 }} }});
keymap.set("n", "x", () => {{ while (true) {{}} }});
keymap.set("n", "a", () => {{ {body} return action.newTab(); }});
"#
    ));
    let cfg = evaluate(Path::new("limit-rebuild.ts"), &source).unwrap();
    let vars = UserVars::default();
    assert!(
        cfg.shell_handlers
            .key(key_index(&cfg, b'x'), 5, &vars)
            .is_err()
    );
    let result = cfg
        .shell_handlers
        .key(key_index(&cfg, b'a'), 5, &vars)
        .unwrap();
    assert!(matches!(result, KeyResult::Action(Action::SpawnTab)));
}

#[test]
fn script_time_limit_reloads_from_saved_configuration() {
    use crate::options::Options;

    let count = busy_loop_count(Duration::from_millis(150));
    let body = busy_loop_body(count);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    let source = |limit: u32| {
        ts(&format!(
            r#"
config({{ script: {{ timeLimit: {limit} }} }});
keymap.set("n", "a", () => {{ {body} return action.newTab(); }});
"#
        ))
    };
    let load = || {
        Options::parse(["--config-file".to_owned(), path.display().to_string()].into_iter())
            .unwrap()
            .unwrap()
    };
    let key_index = |options: &Options| {
        let vk = u16::from(b'A');
        let Some(Action::KeyCallback(index)) = options.keys.lookup(vk, Default::default()) else {
            panic!("function");
        };
        *index
    };
    std::fs::write(&path, source(5)).unwrap();
    let options = load();
    assert!(
        options
            .shell_handlers
            .key(key_index(&options), 5, &UserVars::default())
            .is_err()
    );
    std::fs::write(&path, source(1000)).unwrap();
    let options = load();
    let result = options
        .shell_handlers
        .key(key_index(&options), 5, &UserVars::default())
        .unwrap();
    assert!(matches!(result, KeyResult::Action(Action::SpawnTab)));
}

fn default_sidebar_el(view: ScriptView) -> laztty_render::El {
    let cfg = evaluate(
        Path::new("default-sidebar-content.tsx"),
        &ts(r#"
import { DefaultSidebar } from "laztty/defaults";
config({ sidebar: { width: 24, render: DefaultSidebar } });
"#),
    )
    .unwrap();
    cfg.shell_handlers.set_view(view);
    cfg.shell_handlers
        .render_sidebar()
        .el
        .expect("DefaultSidebar renders")
}

fn el_texts(el: &laztty_render::El, out: &mut Vec<String>) {
    if let Some(text) = &el.text {
        out.push(text.content.as_str().to_owned());
    }
    for child in &el.children {
        el_texts(child, out);
    }
}

fn el_fill_count(el: &laztty_render::El, fill: laztty_render::Color) -> usize {
    usize::from(el.vis.fill == fill)
        + el.children
            .iter()
            .map(|child| el_fill_count(child, fill))
            .sum::<usize>()
}

fn default_sidebar_tab(
    id: u64,
    index: usize,
    program: &str,
    cwd: &str,
    ssh_host: Option<&str>,
    status: Option<&str>,
    progress: Option<(&'static str, Option<u8>)>,
) -> ScriptTab {
    ScriptTab {
        id,
        index,
        active: index == 0,
        title: program.into(),
        cwd: cwd.into(),
        program: program.into(),
        ssh_host: ssh_host.map(str::to_owned),
        status: status.map(str::to_owned),
        progress: progress.map(|(state, percent)| ScriptProgress { state, percent }),
    }
}

fn default_sidebar_view(tabs: Vec<ScriptTab>) -> ScriptView {
    ScriptView {
        session_name: "work".into(),
        tabs,
        active_tab: Some(0),
        active_pane: None,
        focused: true,
        cols: 80,
        rows: 25,
    }
}

#[test]
fn default_sidebar_numbers_duplicate_tabs_and_shows_ssh_targets() {
    let duplicates = default_sidebar_el(default_sidebar_view(vec![
        default_sidebar_tab(1, 0, "nu", "C:/work/laztty", None, None, None),
        default_sidebar_tab(2, 1, "nu", "C:/work/laztty", None, None, None),
        default_sidebar_tab(3, 4, "nvim", "C:/work/guide", None, None, None),
    ]));
    let mut texts = Vec::new();
    el_texts(&duplicates, &mut texts);
    assert_eq!(
        texts,
        ["1 · nu · laztty", "2 · nu · laztty", "nvim · guide",]
    );

    let ssh = default_sidebar_el(default_sidebar_view(vec![
        default_sidebar_tab(
            1,
            0,
            "ssh",
            "C:/work/remote",
            Some("lab.example"),
            Some("Working 41%"),
            None,
        ),
        default_sidebar_tab(
            2,
            1,
            "ssh",
            "C:/work/build",
            Some("build.example"),
            None,
            None,
        ),
        default_sidebar_tab(3, 2, "nu", "C:/work/laztty", None, Some("Paused"), None),
        default_sidebar_tab(4, 3, "cargo", "C:/work/demo/", None, None, None),
    ]));
    let mut texts = Vec::new();
    el_texts(&ssh, &mut texts);
    assert_eq!(
        texts,
        [
            "lab.example · Working 41%",
            "build.example",
            "Paused",
            "cargo · demo",
        ]
    );
}

#[test]
fn default_sidebar_status_colors_follow_progress_and_status() {
    let el = default_sidebar_el(default_sidebar_view(vec![
        default_sidebar_tab(
            1,
            0,
            "nu",
            "C:/work",
            None,
            Some("Failed"),
            Some(("normal", Some(10))),
        ),
        default_sidebar_tab(2, 1, "nu", "C:/work", None, None, Some(("paused", None))),
        default_sidebar_tab(3, 2, "nu", "C:/work", None, None, Some(("error", None))),
        default_sidebar_tab(4, 3, "nu", "C:/work", None, Some("build failed"), None),
        default_sidebar_tab(5, 4, "nu", "C:/work", None, Some("Blocked"), None),
        default_sidebar_tab(6, 5, "nu", "C:/work", None, Some("Running"), None),
        default_sidebar_tab(7, 6, "nu", "C:/work", None, None, None),
    ]));
    let ok = laztty_render::Color::srgb_u8(0x8e, 0xdb, 0xb4);
    let paused = laztty_render::Color::srgb_u8(0xf9, 0xe2, 0xaf);
    let error = laztty_render::Color::srgb_u8(0xf3, 0x8b, 0xa8);
    assert_eq!(el_fill_count(&el, ok), 2, "ok status dots");
    assert_eq!(el_fill_count(&el, paused), 2, "paused status dots");
    assert_eq!(el_fill_count(&el, error), 2, "error status dots");
    let mut texts = Vec::new();
    el_texts(&el, &mut texts);
    assert_eq!(texts.len(), 7, "one title per tab");
}

#[test]
fn strict_props_names_unknown_sidebar_prop() {
    let source = ts(r#"
config({ sidebar: { width: 24, render: () => <box bogus={1} /> } });
"#);
    let cfg = evaluate(Path::new("strict.tsx"), &source).unwrap();
    let rendered = cfg.shell_handlers.render_sidebar();
    let message = rendered.error.expect("unknown prop must fail");
    assert!(message.contains("bogus"), "{message}");
    assert!(!rendered.fatal);
}

#[test]
fn repeated_timer_callbacks_do_not_accumulate_persistent_actions() {
    let source = ts(r#"
config({ script: { timeLimit: 1000 } });
setInterval(() => { action.newTab(); run(action.search()); }, 5);
"#);
    let cfg = evaluate(Path::new("timer-actions.ts"), &source).unwrap();
    let before = {
        let runtime = cfg.shell_handlers.0.as_ref().unwrap();
        let runtime = runtime.borrow();
        runtime.loaded.state.borrow().actions.len()
    };
    std::thread::sleep(Duration::from_millis(40));
    let outcome = cfg.shell_handlers.poll(Instant::now());
    assert!(outcome.error.is_none());
    let after = {
        let runtime = cfg.shell_handlers.0.as_ref().unwrap();
        let runtime = runtime.borrow();
        runtime.loaded.state.borrow().actions.len()
    };
    assert_eq!(
        after, before,
        "callback actions must not enter the persistent table"
    );
}

#[test]
fn exec_uses_cwd_env_and_stdin() {
    let dir = tempfile::Builder::new()
        .prefix("laztty-exec")
        .tempdir()
        .unwrap();
    let command = serde_json::to_string(&[
        "cmd.exe".to_owned(),
        "/d".to_owned(),
        "/c".to_owned(),
        "cd & echo %LAZTTY_TEST_ENV% & findstr /n .".to_owned(),
    ])
    .unwrap();
    let cwd = serde_json::to_string(dir.path().to_str().unwrap()).unwrap();
    let source = ts(&format!(
        r#"
import {{ exec }} from "laztty";
config({{ script: {{ timeLimit: 1000 }} }});
let output = "pending";
export function result() {{ return output; }}
exec({command}, {{ cwd: {cwd}, env: {{ LAZTTY_TEST_ENV: "env-value" }}, stdin: "hello\r\n" }}).then(
  (r) => {{ output = r.code + "|" + r.stdout + "|" + r.stderr; }},
  (e) => {{ output = "error:" + e; }},
);
"#
    ));
    let cfg = evaluate(Path::new("exec-options.ts"), &source).unwrap();
    let text = wait_script_text(&cfg, "result");
    assert!(text.starts_with("0|"), "{text}");
    assert!(text.contains("laztty-exec"), "{text}");
    assert!(text.contains("env-value"), "{text}");
    assert!(text.contains("1:hello"), "{text}");
}

const EXEC_OUTPUT_HELPER: &str = "LAZTTY_EXEC_OUTPUT_HELPER";

/// Writes fixed bytes when this test binary is the child of an `exec` test.
/// Starting it takes milliseconds, unlike a cold `powershell.exe`, so the
/// tests below need neither a longer `exec` timeout nor a PowerShell.
#[test]
fn exec_output_helper() {
    use std::io::Write;
    let Ok(mode) = std::env::var(EXEC_OUTPUT_HELPER) else {
        return;
    };
    let large = vec![b'x'; 1_100_000];
    match mode.as_str() {
        "invalid-utf8" => std::io::stdout().write_all(&[0xFF, 0x41]),
        "large-stdout" => std::io::stdout().write_all(&large),
        "large-stderr" => std::io::stderr().write_all(&large),
        other => panic!("unknown exec helper mode {other}"),
    }
    .unwrap();
}

fn exec_helper_source(mode: &str) -> String {
    let argv = serde_json::to_string(&[
        std::env::current_exe().unwrap().to_str().unwrap(),
        "--exact",
        "config::script::tests::exec_output_helper",
        "--nocapture",
    ])
    .unwrap();
    ts(&format!(
        r#"
import {{ exec }} from "laztty";
config({{ script: {{ timeLimit: 1000 }} }});
let output = "pending";
export function result() {{ return output; }}
exec({argv}, {{ env: {{ {EXEC_OUTPUT_HELPER}: "{mode}" }} }}).then(
  (r) => {{ output = "ok:" + r.code + ":" + r.stdout; }},
  (e) => {{ output = "error:" + e; }},
);
"#
    ))
}

#[test]
fn exec_replaces_invalid_utf8_and_limits_output() {
    let cfg = evaluate(
        Path::new("exec-utf8.ts"),
        &exec_helper_source("invalid-utf8"),
    )
    .unwrap();
    let text = wait_script_text(&cfg, "result");
    assert!(text.starts_with("ok:0:"), "{text:?}");
    assert!(text.contains("\u{fffd}A"), "{text:?}");

    for (mode, expected) in [
        ("large-stdout", "stdout exceeded 1 MiB"),
        ("large-stderr", "stderr exceeded 1 MiB"),
    ] {
        let cfg = evaluate(Path::new("exec-limit.ts"), &exec_helper_source(mode)).unwrap();
        let text = wait_script_text(&cfg, "result");
        assert!(text.contains(expected), "{mode}: {text}");
    }
}

#[test]
fn exec_rejects_when_the_queue_is_full() {
    let command = serde_json::to_string(&[
        "cmd.exe".to_owned(),
        "/d".to_owned(),
        "/c".to_owned(),
        "ping -n 2 127.0.0.1 >nul".to_owned(),
    ])
    .unwrap();
    let source = ts(&format!(
        r#"
import {{ exec }} from "laztty";
config({{ script: {{ timeLimit: 1000 }} }});
let last = "pending";
export function result() {{ return last; }}
setTimeout(() => {{
  for (let i = 0; i < 265; i++) {{
    exec({command}).catch((e) => {{
      if (String(e).includes("queue is full")) last = String(e);
    }});
  }}
}}, 0);
"#
    ));
    let cfg = evaluate(Path::new("exec-queue.ts"), &source).unwrap();
    assert!(cfg.shell_handlers.deadline().is_some());
    std::thread::sleep(Duration::from_millis(20));
    let text = wait_script_text(&cfg, "result");
    assert!(text.contains("queue is full"), "{text}");
}

#[test]
fn closing_exec_terminates_running_children() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready.txt");
    let finished = dir.path().join("finished.txt");
    let command_line = format!(
        "echo ready>{} & ping -n 3 127.0.0.1 >nul & echo done>{}",
        ready.display(),
        finished.display()
    );
    let command = serde_json::to_string(&[
        "cmd.exe".to_owned(),
        "/d".to_owned(),
        "/c".to_owned(),
        command_line,
    ])
    .unwrap();
    let source = ts(&format!(
        r#"
import {{ exec }} from "laztty";
config({{ script: {{ timeLimit: 1000 }} }});
exec({command}).catch(() => {{}});
"#
    ));
    let cfg = evaluate(Path::new("exec-close.ts"), &source).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "child never started");
        cfg.shell_handlers.poll(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    cfg.shell_handlers.close_exec();
    std::thread::sleep(Duration::from_millis(3000));
    assert!(
        !finished.exists(),
        "closing exec must terminate the running child"
    );
}

#[test]
fn dropping_configuration_terminates_running_children() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready.txt");
    let finished = dir.path().join("finished.txt");
    let command_line = format!(
        "echo ready>{} & ping -n 3 127.0.0.1 >nul & echo done>{}",
        ready.display(),
        finished.display()
    );
    let command = serde_json::to_string(&[
        "cmd.exe".to_owned(),
        "/d".to_owned(),
        "/c".to_owned(),
        command_line,
    ])
    .unwrap();
    let source = ts(&format!(
        r#"
import {{ exec }} from "laztty";
config({{ script: {{ timeLimit: 1000 }} }});
exec({command}).catch(() => {{}});
"#
    ));
    let cfg = evaluate(Path::new("exec-drop.ts"), &source).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "child never started");
        cfg.shell_handlers.poll(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(cfg);
    std::thread::sleep(Duration::from_millis(3000));
    assert!(
        !finished.exists(),
        "dropping the configuration must terminate the running child"
    );
}

#[test]
fn handlers_for_one_event_share_one_time_limit() {
    let cfg = evaluate(
        Path::new("budget.ts"),
        &ts(r#"
for (let i = 0; i < 5; i++) on("commandFinished", () => action.newTab());
"#),
    )
    .unwrap();
    // Each read of the clock moves 4 ms: the first two handlers fit in the
    // default 10 ms limit, the third would start after it is used up.
    budget::test_clock::set_step(Duration::from_millis(4));
    cfg.shell_handlers.set_clock(budget::test_clock::stepping);
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 1,
            event: ShellEvent::CommandFinished { exit_code: 0 },
        },
        &UserVars::default(),
    );
    assert!(
        matches!(
            outcome.actions.as_slice(),
            [Action::SpawnTab, Action::SpawnTab]
        ),
        "{} actions",
        outcome.actions.len()
    );
    let error = outcome.error.expect("skipped handlers are reported");
    assert!(format!("{error:#}").contains("10 ms"), "{error:#}");

    // Running out of the shared budget is not a VM timeout: the runtime stays
    // and the next event starts with a full budget.
    budget::test_clock::set_step(Duration::ZERO);
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id: 1,
            event: ShellEvent::CommandFinished { exit_code: 0 },
        },
        &UserVars::default(),
    );
    assert_eq!(outcome.actions.len(), 5);
    assert!(outcome.error.is_none());
}

fn runtime_with_vm_limit(source: &str, vm_limit: Duration) -> ShellHandlers {
    let sources = Sources::new().with("laztty.ts", source).entry("laztty.ts");
    let attempt = evaluate_attempt(sources.clone(), vm_limit);
    let (loaded, _) = finish_loaded(attempt, None).unwrap();
    loaded
        .state
        .borrow_mut()
        .set_overrun_clock(budget::test_clock::stepping);
    ShellHandlers::new(Runtime {
        sources,
        loaded,
        needs_rebuild: false,
        rebuild_failures: 0,
        resume_taken: false,
        started: Instant::now(),
        waker: None,
        clock: budget::thread_cpu,
    })
}

fn loaded_state(handlers: &ShellHandlers) -> Rc<RefCell<State>> {
    Rc::clone(&handlers.0.as_ref().unwrap().borrow().loaded.state)
}

#[test]
fn a_vm_kept_from_the_500ms_retry_still_holds_callbacks_to_the_time_limit() {
    // Loading needed the 500 ms retry, so the VM stops calls only at 500 ms.
    // A 40 ms callback must still count as past the default 10 ms limit.
    let handlers = runtime_with_vm_limit(
        &ts(r#"keymap.set("n", "a", () => action.newTab());"#),
        Duration::from_millis(u64::from(LOADING_RETRY_TIME_LIMIT_MS)),
    );
    budget::test_clock::set_step(Duration::from_millis(40));
    let before = loaded_state(&handlers);
    let result = handlers.key(0, 5, &UserVars::default()).unwrap();
    // The call already ran; it cannot be taken back, only stopped from recurring.
    assert!(matches!(result, KeyResult::Action(Action::SpawnTab)));
    let errors = handlers.take_callback_errors();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("script.timeLimit (10 ms)")),
        "{errors:?}"
    );
    // The next entry reloads the configuration instead of reusing that VM.
    handlers.rebuild().unwrap();
    assert!(!Rc::ptr_eq(&before, &loaded_state(&handlers)));
}

#[test]
fn a_vm_built_with_the_time_limit_needs_no_second_watch() {
    let handlers = runtime_with_vm_limit(
        &ts(r#"keymap.set("n", "a", () => action.newTab());"#),
        Duration::from_millis(u64::from(DEFAULT_TIME_LIMIT_MS)),
    );
    budget::test_clock::set_step(Duration::from_millis(40));
    let before = loaded_state(&handlers);
    assert!(before.borrow().overrun_limit().is_none());
    handlers.key(0, 5, &UserVars::default()).unwrap();
    assert!(handlers.take_callback_errors().is_empty());
    handlers.rebuild().unwrap();
    assert!(Rc::ptr_eq(&before, &loaded_state(&handlers)));
}

#[test]
fn loading_through_the_500ms_retry_measures_callbacks_against_the_time_limit() {
    let count = busy_loop_count(Duration::from_millis(150));
    let body = busy_loop_body(count);
    let source = ts(&format!(
        r#"
keymap.set("n", "a", () => action.newTab());
{body}
"#
    ));
    let cfg = evaluate(Path::new("limit-retry-watch.ts"), &source).unwrap();
    let limit = loaded_state(&cfg.shell_handlers).borrow().overrun_limit();
    assert_eq!(
        limit,
        Some(Duration::from_millis(u64::from(DEFAULT_TIME_LIMIT_MS)))
    );
}

const AWAITING_HANDLER: &str = r#"
const waiting = [];
on("commandFinished", async () => {
  await new Promise((resolve) => waiting.push(resolve));
  run(action.sendText("late"));
});
export function releaseOne() {
  setTimeout(() => waiting.shift()(), 0);
}
export function release() {
  setTimeout(() => { for (const resolve of waiting.splice(0)) resolve(); }, 0);
}
export function later() {
  setTimeout(() => run(action.newTab()), 0);
}
"#;

fn finish_command(cfg: &Config, pane_id: u64) {
    let outcome = cfg.shell_handlers.dispatch(
        &PaneEvent {
            pane_id,
            event: ShellEvent::CommandFinished { exit_code: 0 },
        },
        &UserVars::default(),
    );
    assert!(outcome.async_pending);
    assert!(outcome.actions.is_empty());
}

fn call_export(cfg: &Config, name: &str) {
    let runtime = cfg.shell_handlers.0.as_ref().unwrap();
    runtime.borrow().loaded.script.query(name, []).unwrap();
}

#[test]
fn async_action_batches_follow_pending_panes_across_polls() {
    // Exercise real TS jobs and the production poll boundary. Resolve only
    // the oldest handler so an ambiguous batch can become unambiguous again.
    let cfg = evaluate(Path::new("pending.ts"), &ts(AWAITING_HANDLER)).unwrap();
    for arrivals in [vec![7, 7], vec![8, 7, 7], vec![7, 8, 7], vec![8, 8, 7]] {
        for &pane in &arrivals {
            finish_command(&cfg, pane);
        }
        for pending in (0..arrivals.len()).map(|i| &arrivals[i..]) {
            call_export(&cfg, "releaseOne");
            let polled = cfg
                .shell_handlers
                .poll(Instant::now() + Duration::from_secs(1));
            if pending.iter().all(|id| *id == pending[0]) {
                assert!(polled.error.is_none(), "{:?}", polled.error);
                assert_eq!(polled.source_pane, Some(pending[0]));
                assert!(
                    matches!(polled.actions.as_slice(), [Action::SendString(s)] if s == "late")
                );
            } else {
                assert!(polled.actions.is_empty());
                assert!(polled.source_pane.is_none());
                assert!(polled.error.unwrap().to_string().contains("several panes"));
            }
        }
        call_export(&cfg, "later");
        let timer = cfg
            .shell_handlers
            .poll(Instant::now() + Duration::from_secs(1));
        assert_eq!(timer.source_pane, None);
        assert!(matches!(timer.actions.as_slice(), [Action::SpawnTab]));
    }
}

#[test]
fn actions_after_an_await_reach_the_pane_whose_event_started_the_handler() {
    let cfg = evaluate(Path::new("origin.ts"), &ts(AWAITING_HANDLER)).unwrap();
    finish_command(&cfg, 7);
    // The user moves to another pane while the handler awaits; the window
    // would send unaddressed text to that pane, so the poll must name pane 7.
    call_export(&cfg, "release");
    let polled = cfg
        .shell_handlers
        .poll(Instant::now() + Duration::from_secs(1));
    assert!(polled.error.is_none(), "{:?}", polled.error);
    assert!(
        matches!(polled.actions.as_slice(), [Action::SendString(text)] if text == "late"),
        "{} actions",
        polled.actions.len()
    );
    assert_eq!(polled.source_pane, Some(7));

    // Once the handler has finished, a timer's action is unaddressed again.
    call_export(&cfg, "later");
    let polled = cfg
        .shell_handlers
        .poll(Instant::now() + Duration::from_secs(2));
    assert!(matches!(polled.actions.as_slice(), [Action::SpawnTab]));
    assert_eq!(polled.source_pane, None);
}

#[test]
fn actions_after_awaits_from_several_panes_are_not_guessed() {
    let cfg = evaluate(Path::new("origins.ts"), &ts(AWAITING_HANDLER)).unwrap();
    finish_command(&cfg, 7);
    finish_command(&cfg, 8);
    call_export(&cfg, "release");
    let polled = cfg
        .shell_handlers
        .poll(Instant::now() + Duration::from_secs(1));
    assert!(
        polled.actions.is_empty(),
        "{} actions",
        polled.actions.len()
    );
    let error = polled.error.expect("skipped actions are reported");
    assert!(format!("{error:#}").contains("several panes"), "{error:#}");
}

#[test]
fn a_rejected_awaiting_handler_releases_its_pane() {
    let cfg = evaluate(
        Path::new("origin-reject.ts"),
        &ts(r#"
let fail = () => {};
on("commandFinished", async () => {
  await new Promise((_, reject) => { fail = reject; });
});
export function reject() { setTimeout(() => fail(new Error("boom")), 0); }
export function later() { setTimeout(() => run(action.newTab()), 0); }
"#),
    )
    .unwrap();
    finish_command(&cfg, 7);
    call_export(&cfg, "reject");
    cfg.shell_handlers
        .poll(Instant::now() + Duration::from_secs(1));
    call_export(&cfg, "later");
    let polled = cfg
        .shell_handlers
        .poll(Instant::now() + Duration::from_secs(2));
    assert!(matches!(polled.actions.as_slice(), [Action::SpawnTab]));
    assert_eq!(polled.source_pane, None);
}

#[test]
fn link_click_defaults_and_configured_handling() {
    let url = "file:///C:/test%20file.png";
    let path = r"C:\test file.png";
    let handlers = ShellHandlers::default();
    assert!(handlers.open_link(url, Some(path), 17).unwrap());
    let cfg = evaluate(
        Path::new("laztty.ts"),
        &ts(r#"
        config({ openLink(link) {
            if (link.paneId !== 17) throw new Error("pane");
            if (link.url === "file:///C:/test%20file.png") {
                if (link.path !== "C:\\test file.png") throw new Error("path");
                run(action.sendText(link.path));
                return "handled";
            }
            if ("path" in link) throw new Error("web path");
            if (link.url === "https://example.org/default") return "default";
        } });
        config({font: {size: 12}});
    "#),
    )
    .unwrap();
    assert!(!cfg.shell_handlers.open_link(url, Some(path), 17).unwrap());
    assert!(matches!(
        cfg.shell_handlers.take_pending_actions().as_slice(),
        [Action::SendString(value)] if value == path
    ));
    assert!(
        cfg.shell_handlers
            .open_link("https://example.org/default", None, 17)
            .unwrap()
    );
    assert!(
        !cfg.shell_handlers
            .open_link("https://example.org/ignore", None, 17)
            .unwrap()
    );
    assert!(cfg.shell_handlers.open_link(url, Some(path), 18).is_err());
}

#[test]
fn invalid_link_callback_results_never_fall_back_to_default_open() {
    for body in [
        "return 'typo';",
        "return true;",
        "return null;",
        "return action.newTab();",
        "throw new Error('failed');",
        "return Promise.resolve('default');",
    ] {
        let cfg = evaluate(
            Path::new("laztty.ts"),
            &ts(&format!("config({{openLink(){{{body}}}}});")),
        )
        .unwrap();
        assert!(
            cfg.shell_handlers
                .open_link("https://example.org/", None, 17)
                .is_err(),
            "{body}"
        );
    }
    assert!(
        evaluate(
            Path::new("laztty.ts"),
            &ts("config({openLink: 'default'});")
        )
        .is_err()
    );
}
