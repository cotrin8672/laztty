use super::*;

#[test]
fn resume_shorthand_is_exact_and_never_enables_unattended_launch() {
    for (value, enabled) in [("'off'", false), ("'ask'", true)] {
        let source = format!("return {{ program_resume = {value} }}");
        let cfg = evaluate(Path::new("laztty.lua"), &source).unwrap();
        assert_eq!(cfg.program_resume.enabled, enabled);
        assert!(cfg.program_resume.rules.is_empty());
    }
    for unsupported in ["'auto'", "'ASK'", "'allowlist'", "true", "42"] {
        let source = format!("return {{ program_resume = {unsupported} }}");
        assert!(
            evaluate(Path::new("laztty.lua"), &source).is_err(),
            "{unsupported}"
        );
    }
}

#[test]
fn command_finished_callback_can_set_and_reset_the_cursor_color() {
    let source = r##"
            local laztty = require 'laztty'
            laztty.on_command_finished(function(event)
                assert(event.pane_id == 27 and math.type(event.exit_code) == 'integer')
                if event.exit_code ~= 0 then
                    return laztty.action.set_cursor_color('#f07878')
                end
                return laztty.action.set_cursor_color()
            end)
            return {}
        "##;
    let cfg = evaluate(Path::new("laztty.lua"), source).unwrap();
    assert!(cfg.shell_handlers.filter().command_finished);
    let result = |exit_code| {
        cfg.shell_handlers.dispatch(&PaneEvent {
            pane_id: 27,
            event: ShellEvent::CommandFinished { exit_code },
        })
    };
    assert!(matches!(
        result(-42).unwrap(),
        Some(Action::SetCursorColor { color: Some(color) }) if color == "#f07878"
    ));
    assert!(matches!(
        result(0).unwrap(),
        Some(Action::SetCursorColor { color: None })
    ));
}

#[test]
fn user_var_handlers_receive_each_event_and_reload_from_config() {
    use crate::options::Options;
    use laztty_session::Direction;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.lua");
    let load = || {
        Options::parse(["--config-file".into(), path.display().to_string()].into_iter())
            .unwrap()
            .unwrap()
            .shell_handlers
    };
    std::fs::write(
        &path,
        r#"
            local l = require 'laztty'
            local seen = 0
            l.on_user_var_set('navigate', function(event)
                assert(event.name == 'navigate')
                assert(event.pane_id == 27 and math.type(event.pane_id) == 'integer')
                if event.value == 'timeout' then while true do end end
                if event.value == 'invalid' then return true end
                if event.value == '日本' then
                    seen = seen + 1
                    return l.action.adjust_pane_size('Right', seen)
                end
            end)
            l.on_user_var_set('fallback', l.action.activate_pane_direction('Left'))
            return {}
            "#,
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
    assert!(
        handlers
            .dispatch(&user_var(27, "unregistered", ""))
            .unwrap()
            .is_none()
    );
    assert!(
        handlers
            .dispatch(&user_var(27, "navigate", ""))
            .unwrap()
            .is_none()
    );
    let error = handlers
        .dispatch(&user_var(u64::MAX, "navigate", ""))
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("Lua integer range"));
    assert!(matches!(
        handlers
            .dispatch(&user_var(27, "navigate", "日本"))
            .unwrap(),
        Some(Action::AdjustPaneSize(Direction::Right, 1))
    ));
    assert!(
        handlers
            .dispatch(&user_var(27, "navigate", "invalid"))
            .is_err()
    );
    let error = handlers
        .dispatch(&user_var(27, "navigate", "timeout"))
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("timed out"));
    assert!(matches!(
        handlers
            .dispatch(&user_var(27, "navigate", "日本"))
            .unwrap(),
        Some(Action::AdjustPaneSize(Direction::Right, 2))
    ));
    assert!(matches!(
        handlers.dispatch(&user_var(27, "fallback", "set")).unwrap(),
        Some(Action::ActivatePaneDirection(Direction::Left))
    ));
    std::fs::write(&path, "return {}").unwrap();
    let handlers = load();
    assert!(handlers.filter().is_empty());
    assert!(
        handlers
            .dispatch(&user_var(27, "navigate", "日本"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn snake_case_factories_decode_every_action_without_pascal_aliases() {
    let source = r#"
            local api = require 'laztty'
            local act = api.action
            local args = {
                spawn_command_in_new_tab = {{args={'nu'}}}, spawn_command_in_new_window = {{args={'nu'}}},
                spawn_ssh_in_new_tab = {{host='tab-host'}}, spawn_ssh_in_new_window = {{host='window-host'}},
                scroll_by_prompt = {-1},
                scroll_by_page = {1}, scroll_by_line = {3}, send_string = {'hello'},
                split_pane = {{direction='right'}}, activate_pane_direction = {'Left'},
                adjust_pane_size = {'down',2}, adjust_sidebar_width = {-2}, activate_tab_relative = {-1}, activate_tab = {-1},
                close_current_tab = {{confirm=false}}, close_current_pane = {{confirm=true}},
                activate_key_table = {{name='resize',one_shot=true}}, set_cursor_color = {'#f07878'},
            }
            local count = 0
            for name, factory in pairs(act) do
                if name:match('^%l') then
                    local values = args[name] or {}
                    local action = factory(table.unpack(values))
                    local pascal = name:gsub('^%l',string.upper):gsub('_(%l)',string.upper):gsub('Webview','WebView')
                    assert(action.kind == pascal and act[pascal] == nil)
                    api.keymap.set('n','key'..count, action)
                    count = count + 1
                end
            end
            assert(count == 38)
            api.keymap.set('resize','q',act.pop_key_table())
            return {}
        "#;
    let cfg = evaluate(Path::new("actions.lua"), source).unwrap();
    assert_eq!(cfg.keymap.bindings().count(), 39);
}

#[test]
fn no_argument_actions_reject_explicit_targets() {
    for (name, old_target) in [
        ("search", "CurrentSelectionOrEmptyString"),
        ("clear_scrollback", "ScrollbackOnly"),
        ("copy_to", "Clipboard"),
        ("paste_from", "Clipboard"),
    ] {
        for args in [format!("'{old_target}'"), "nil".to_owned()] {
            let source = format!(
                "local l=require 'laztty'; l.keymap.set('n','x',l.action.{name}({args})); return {{}}"
            );
            let error = evaluate(Path::new("actions.lua"), &source).err().unwrap();
            assert!(
                format!("{error:#}").contains("expects no arguments"),
                "{name}({args})"
            );
        }
    }
}

#[test]
fn lua_profile_applies_settings_and_named_mode_bindings() {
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
    let path = dir.path().join("laztty.lua");
    let source = r#"
            local laztty = require 'laztty'
            local config = laztty.config_builder()
            local act = laztty.action
            config.default_prog = {'cmd.exe'}
            config.launch_menu = {{label='Shell', args={'cmd.exe'}}}
            config.color_output = 'always'
            config.font = laztty.font('Consolas')
            config.font_size = 11
            config.font_zoom_factor = 1.125
            config.synthetic_bold = true
            config.win32_system_backdrop = 'Acrylic'
            config.window_decorations = 'TITLE|RESIZE'
            config.window_background_opacity = 0.625
            config.backdrop_toggle_opacity = 0.75
            config.colors = {
                split = '#7b8496', pane_focus_glow = '#9dc7f4',
                selection_fg = '#ffffff', selection_bg = '#3c4048', compose_cursor = '#ffbd5e',
                ansi = {'#101010', '#202020', '#303030', '#404040', '#505050', '#606060', '#707070', '#808080'},
                brights = {'#909090', '#a0a0a0', '#b0b0b0', '#c0c0c0', '#d0d0d0', '#e0e0e0', '#f0f0f0', '#ffffff'},
            }
            config.report_unmodified_auxiliary_buttons = false
            config.start_maximized = true
            config.status_line = {accent='#123456', tab_max_width=30}
            config.initial_cols = 92
            config.initial_rows = 34
            config.default_cursor_style = 'SteadyBar'
            config.cursor_blink_rate = 420
            config.cursor_jump_trail = true
            local set = laztty.keymap.set
            laztty.g.mapleader='<C-Space>'; laztty.o.timeoutlen=1000
            set('n','<F12>',act.toggle_full_screen())
            set('n','<C-c>',act.copy_or_interrupt())
            set('resize','<Left>',act.adjust_pane_size('left',1))
            set('resize','<Right>',act.adjust_pane_size('right',2))
            set('resize','=',act.adjust_sidebar_width(2))
            set('resize','-',act.adjust_sidebar_width(-3))
            set('resize','<Esc>',act.pop_key_table())
            set('n','<F9>',act.activate_key_table {name='resize',one_shot=false})
            return config
        "#;
    std::fs::write(&path, source).unwrap();
    let options =
        Options::parse(["--config-file".to_owned(), path.display().to_string()].into_iter())
            .unwrap()
            .unwrap();
    let rgb = |hex| super::super::parse_rgb(hex).unwrap();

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
    assert_eq!(options.status_line.tab_max_width.get(), 30);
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
fn key_functions_read_pane_user_vars_and_return_an_action_or_nil() {
    use laztty_session::Direction;

    let cfg = evaluate(
        Path::new("laztty.lua"),
        r#"
            local laztty = require 'laztty'
            local act = laztty.action
            laztty.keymap.set('n','<C-h>', function(event)
                assert(event.pane_id == 27 and math.type(event.pane_id) == 'integer')
                if event.user_vars.IS_NVIM == 'true' then return nil end
                return act.activate_pane_direction('left')
            end)
            local set=laztty.keymap.set
            set('modal','x',function() while true do end end)
            set('n','<C-l>',function() return act.spawn_tab() end)
            set('n','<C-k>',function() return 'Up' end)
            set('n','<C-j>',function() return {kind='KeyCallback',value=0} end)
            set('direct','y',function() return act.pop_key_table() end)
            return {}
            "#,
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
        Some(Action::ActivatePaneDirection(Direction::Left))
    ));
    assert!(key(left, &vars(&[("IS_NVIM", "true")])).unwrap().is_none());
    assert!(matches!(
        key(index("l", "CTRL", None), &vars(&[])).unwrap(),
        Some(Action::SpawnTab)
    ));
    assert!(key(index("k", "CTRL", None), &vars(&[])).is_err());
    let error = key(index("j", "CTRL", None), &vars(&[])).err().unwrap();
    assert!(format!("{error:#}").contains("expected a laztty action"));
    assert!(matches!(
        key(index("y", "", Some("direct")), &vars(&[])).unwrap(),
        Some(Action::PopKeyTable)
    ));
    let error = key(index("x", "", Some("modal")), &vars(&[]))
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("timed out"));
    // The runtime stays usable after a timeout.
    assert!(key(left, &vars(&[("IS_NVIM", "true")])).unwrap().is_none());
}

#[test]
fn lua_profiles_still_reject_unknown_fields_and_invalid_values() {
    let path = Path::new("laztty.lua");
    for (source, expected) in [
        ("return {initial_row=30}", "unknown field"),
        ("return {colors={split_line='#ffffff'}}", "unknown field"),
        (
            "return {status_line={accent_tint='#ffffff'}}",
            "unknown field",
        ),
        (
            "return {default_prog={[1]='cmd.exe', name='Shell'}}",
            "default_prog must be a list",
        ),
        (
            "return {initial_cols=1}",
            "initial_cols must be between 2 and 32767",
        ),
        (
            "local a = require('laztty').action; a.adjust_pane_size {'Left', 0}; return {}",
            "expected positive cell count",
        ),
        (
            "local a = require('laztty').action; a.adjust_pane_size {'Left', 1, 2}; return {}",
            "adjust_pane_size expects direction and cell count",
        ),
        (
            "local a = require('laztty').action; a.adjust_sidebar_width(0); return {}",
            "adjust_sidebar_width expects a non-zero column count",
        ),
        (
            "local a = require('laztty').action; a.adjust_sidebar_width(1.5); return {}",
            "adjust_sidebar_width expects a non-zero column count",
        ),
        (
            "require('laztty').on_user_var_set('bad;name', function() end); return {}",
            "invalid OSC 1337 user variable name",
        ),
        (
            "require('laztty').on_user_var_set('test', 1); return {}",
            "expected a Lua function or laztty action",
        ),
        (
            "local s=require('laztty').keymap.set;s('n','a',function() end);s('n','b',{kind='KeyCallback',value=999});return {}",
            "expected a laztty action",
        ),
        (
            "require('laztty').keymap.set('n','a','<S-1>');return {}",
            "use the resulting character literally",
        ),
        (
            "require('laztty').keymap.set('n','a','<S-/>');return {}",
            "use the resulting character literally",
        ),
        (
            "require('laztty').keymap.set('n','a',{kind='KeyCallback',value=0});return {}",
            "expected a laztty action",
        ),
        (
            "require('laztty').on_user_var_set('test', {kind='KeyCallback', value=0}); return {}",
            "expected a laztty action",
        ),
    ] {
        let error = super::super::evaluate(path, source).err().expect(source);
        assert!(error.to_string().contains(expected), "{source}: {error:#}");
    }
}

#[test]
fn appearance_recipe_uses_the_terminal_config() {
    let guide = include_str!("../../../../../guide/docs/config/appearance.md");
    let mut source =
        String::from("local laztty = require 'laztty'\nlocal config = laztty.config_builder()\n");
    for block in guide.split("```lua").skip(1) {
        source.push_str(block.split_once("```").unwrap().0);
    }
    source.push_str("return config");
    let cfg = super::super::evaluate(Path::new("laztty.lua"), &source).unwrap();
    assert_eq!(cfg.font.as_deref(), Some("Cascadia Mono"));
    assert_eq!(cfg.font_size, 13.5);
    assert_eq!(cfg.window_background_opacity, Some(0.85));
    assert!(matches!(
        cfg.win32_system_backdrop,
        super::super::Backdrop::Acrylic
    ));
    assert_eq!(
        cfg.default_cursor_style.terminal(),
        (laztty_terminal_api::CursorShape::Beam, true)
    );
    assert_eq!(cfg.cursor_blink_rate, 500);
    assert!(cfg.cursor_jump_trail);
    let bare = super::super::evaluate(Path::new("laztty.lua"), "return {}").unwrap();
    assert!(!bare.cursor_jump_trail);
    let palette = cfg.colors.palette().unwrap();
    let color = |hex| Some(super::super::parse_rgb(hex).unwrap());
    assert_eq!(palette.foreground, color("#e6e8eb"));
    assert_eq!(palette.background, color("#171a20"));
    assert_eq!(palette.cursor_fg, color("#171a20"));
    assert_eq!(palette.cursor_bg, color("#ffd166"));
    assert_eq!(palette.cursor_border, color("#ffd166"));
    assert_eq!(Some(palette.pane_focus_glow()), color("#9dc7f4"));
}

#[test]
fn pane_focus_glow_defaults_and_requires_rgb() {
    let path = Path::new("laztty.lua");
    let cfg = super::super::evaluate(path, "return {}").unwrap();
    let palette = cfg.colors.palette().unwrap();
    assert_eq!(
        palette.pane_focus_glow(),
        super::super::parse_rgb("#8edbb4").unwrap()
    );

    let cfg =
        super::super::evaluate(path, "return { colors = { pane_focus_glow = '#1234' } }").unwrap();
    let error = cfg.colors.palette().err().unwrap();
    assert!(error.to_string().contains("expected #RRGGBB"));
}

#[test]
fn config_file_rejects_removed_static_webview_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.lua");
    std::fs::write(&path, "local c=require('laztty').config_builder(); c.webview={html='index.html', columns=2, rows=1}; return c").unwrap();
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
fn recovery_filter_is_local_single_use_and_has_no_automatic_launch_result() {
    let run = |body: &str| {
        let source = format!("return {{program_resume = function(p) {body} end}}");
        let mut config = evaluate(Path::new("laztty.lua"), &source).unwrap();
        assert!(config.program_resume.enabled);
        assert!(config.program_resume.rules.is_empty());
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
    let mut filter = run(r#"
        assert(io == nil and os == nil and package == nil and debug == nil)
        local count = 0
        for _ in pairs(p) do count = count + 1 end
        assert(count == 4)
        assert(p.owner == 'shell' and p.cwd == [[C:\Work]] and p.executable == [[C:\Apps\editor.exe]])
        assert(#p.argv == 3 and p.argv[1] == 'editor' and p.argv[2] == '' and p.argv[3] == 'a b')
        return 'skip'
    "#);
    assert!(filter.first_inspection(prompt.pane));
    assert!(!filter.first_inspection(prompt.pane));
    assert!(filter.skips(&prompt));
    prompt.id += 1;
    assert!(
        !filter.skips(&prompt),
        "reopening the pane must not call the filter again"
    );

    prompt.job = false;
    assert!(run("assert(p.owner == 'root'); return 'skip'").skips(&prompt));
    for body in [
        "return 'ask'",
        "return 'auto'",
        "return true",
        "return {}",
        "return nil",
        "error('failed')",
        "for i=1,50000000 do end; return 'skip'",
    ] {
        assert!(!run(body).skips(&prompt), "{body}");
    }

    // If the server cannot verify the candidate, even a callback that always skips
    // must not be called. Its private counter verifies that no data were delivered.
    let mut cfg = evaluate(
        Path::new("laztty.lua"),
        "local n=0; return {program_resume=function(p) n=n+1; return n==1 and 'skip' or 'ask' end}",
    )
    .unwrap();
    let mut filter = cfg.shell_handlers.take_resume_review().unwrap();
    prompt.policy_eligible = false;
    assert!(!filter.skips(&prompt));
    prompt.pane += 1;
    prompt.policy_eligible = true;
    assert!(filter.skips(&prompt));
}
