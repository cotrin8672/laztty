use super::{Action, Config};
use crate::session_wire::{PaneEvent, ShellEventFilter};
use anyhow::{Context, Result, ensure};
use laztty_core::{ShellEvent, UserVars};
use mlua::{Function, HookTriggers, Lua, LuaSerdeExt, Table, Value, VmState, chunk::ChunkMode};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct ShellHandlers(Option<ShellRuntime>);

struct ShellRuntime {
    handlers: Handlers,
    lua: Lua,
}

#[derive(Default)]
struct Handlers {
    user_vars: BTreeMap<String, UserVarHandler>,
    command_finished: Option<Function>,
    keys: Vec<Function>,
}

enum UserVarHandler {
    Action(Action),
    Callback(Function),
}

impl ShellHandlers {
    pub(crate) fn filter(&self) -> ShellEventFilter {
        self.0
            .as_ref()
            .map_or_else(ShellEventFilter::default, |runtime| ShellEventFilter {
                user_vars: runtime.handlers.user_vars.keys().cloned().collect(),
                command_finished: runtime.handlers.command_finished.is_some(),
            })
    }

    pub(crate) fn dispatch(&self, event: &PaneEvent) -> Result<Option<Action>> {
        let Some(runtime) = &self.0 else {
            return Ok(None);
        };
        let callback = match &event.event {
            ShellEvent::UserVarSet { name, .. } => match runtime.handlers.user_vars.get(name) {
                Some(UserVarHandler::Action(action)) => return Ok(Some(action.clone())),
                Some(UserVarHandler::Callback(callback)) => Some(callback),
                None => None,
            },
            ShellEvent::CommandFinished { .. } => runtime.handlers.command_finished.as_ref(),
        };
        let Some(callback) = callback else {
            return Ok(None);
        };
        runtime
            .call_event(callback, event)
            .with_context(|| match &event.event {
                ShellEvent::UserVarSet { name, .. } => {
                    format!("Lua handler for user variable {name:?}")
                }
                ShellEvent::CommandFinished { .. } => "Lua handler for command completion".into(),
            })
    }

    /// Runs the function bound to a key. `None` sends the key to the pane.
    pub(crate) fn key(
        &self,
        index: usize,
        pane_id: u64,
        user_vars: &UserVars,
    ) -> Result<Option<Action>> {
        let runtime = self.0.as_ref().context("no Lua key function is loaded")?;
        let callback = runtime
            .handlers
            .keys
            .get(index)
            .context("unknown Lua key function")?;
        runtime
            .call_key(callback, pane_id, user_vars)
            .context("Lua key function")
    }
}

impl ShellRuntime {
    fn call_event(&self, callback: &Function, event: &PaneEvent) -> mlua::Result<Option<Action>> {
        let data = self.event(event.pane_id, 3)?;
        match &event.event {
            ShellEvent::UserVarSet { name, value } => {
                data.set("name", name.as_str())?;
                data.set("value", value.as_str())?;
            }
            ShellEvent::CommandFinished { exit_code } => data.set("exit_code", *exit_code)?,
        }
        self.call(callback, data, "Lua shell event handler timed out")
    }

    fn call_key(
        &self,
        callback: &Function,
        pane_id: u64,
        user_vars: &UserVars,
    ) -> mlua::Result<Option<Action>> {
        let data = self.event(pane_id, 2)?;
        let vars = self.lua.create_table()?;
        for (name, value) in user_vars.iter() {
            vars.set(name.as_str(), value.as_str())?;
        }
        data.set("user_vars", vars)?;
        self.call(callback, data, "Lua key function timed out")
    }

    fn event(&self, pane_id: u64, fields: usize) -> mlua::Result<Table> {
        let pane_id = i64::try_from(pane_id)
            .map_err(|_| mlua::Error::runtime("pane ID exceeds the Lua integer range"))?;
        let data = self.lua.create_table_with_capacity(0, fields)?;
        data.set("pane_id", pane_id)?;
        Ok(data)
    }

    fn call(
        &self,
        callback: &Function,
        data: Table,
        timeout: &'static str,
    ) -> mlua::Result<Option<Action>> {
        let lua = &self.lua;
        set_deadline(lua, 10, timeout)?;
        let result = callback.call::<Value>(data);
        lua.remove_hook();
        match result? {
            Value::Nil => Ok(None),
            action => action_value(lua, action).map(Some),
        }
    }
}

/// Converts a Lua action. Key functions exist only as bound keys, never as results.
fn action_value(lua: &Lua, value: Value) -> mlua::Result<Action> {
    match lua.from_value(value)? {
        Action::KeyCallback(_) => Err(mlua::Error::runtime("expected a laztty action")),
        action => Ok(action),
    }
}

fn set_deadline(lua: &Lua, milliseconds: u64, message: &'static str) -> mlua::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(milliseconds);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(10_000),
        move |_, _| {
            if Instant::now() >= deadline {
                return Err(mlua::Error::runtime(message));
            }
            Ok(VmState::Continue)
        },
    )
}

pub(super) fn evaluate(path: &Path, source: &str) -> Result<Config> {
    let lua = Lua::new();
    lua.set_memory_limit(32 * 1024 * 1024)?;
    set_deadline(&lua, 500, "Lua configuration timed out")?;

    let api: Table = lua
        .load(include_str!("api.lua"))
        .set_name("laztty API")
        .eval()?;
    let finish: Function = api.get("finish")?;
    api.set("finish", Value::Nil)?;
    let handlers = Rc::new(RefCell::new(Some(Handlers::default())));
    api.set(
        "on_user_var_set",
        lua.create_function({
            let handlers = handlers.clone();
            move |lua, (name, handler): (Value, Value)| {
                let mut handlers = handlers.borrow_mut();
                let handlers = handlers.as_mut().ok_or_else(|| {
                    mlua::Error::runtime(
                        "on_user_var_set must be called while loading the configuration",
                    )
                })?;
                let Value::String(name) = name else {
                    return Err(mlua::Error::runtime("expected a user variable name string"));
                };
                let name = name.to_str()?;
                if !laztty_core::UserVars::valid_name(name.as_ref()) {
                    return Err(mlua::Error::runtime("invalid OSC 1337 user variable name"));
                }
                let handler = match handler {
                    Value::Function(callback) => UserVarHandler::Callback(callback),
                    Value::Table(_) => UserVarHandler::Action(action_value(lua, handler)?),
                    _ => {
                        return Err(mlua::Error::runtime(
                            "expected a Lua function or laztty action",
                        ));
                    }
                };
                handlers.user_vars.insert(name.to_owned(), handler);
                Ok(())
            }
        })?,
    )?;
    api.set(
        "on_command_finished",
        lua.create_function({
            let handlers = handlers.clone();
            move |_, callback: Function| {
                let mut handlers = handlers.borrow_mut();
                let handlers = handlers.as_mut().ok_or_else(|| {
                    mlua::Error::runtime(
                        "on_command_finished must be called while loading the configuration",
                    )
                })?;
                handlers.command_finished = Some(callback);
                Ok(())
            }
        })?,
    )?;
    let env = lua.create_table()?;
    for name in [
        "assert", "error", "ipairs", "pairs", "next", "type", "tonumber", "tostring", "math",
        "string", "table", "utf8",
    ] {
        env.set(name, lua.globals().get::<Value>(name)?)?;
    }
    env.set(
        "require",
        lua.create_function(move |_, name: String| {
            if name != "laztty" {
                return Err(mlua::Error::runtime(format!(
                    "unknown configuration module {name:?}"
                )));
            }
            Ok(api.clone())
        })?,
    )?;
    let data: Table = lua
        .load(source.trim_start_matches('\u{feff}'))
        .set_mode(ChunkMode::Text)
        .set_name(format!("@{}", path.display()))
        .set_environment(env)
        .eval()?;
    finish.call::<()>(&data)?;
    for field in ["keys", "default_prog"] {
        if let Some(items) = data.get::<Option<Table>>(field)? {
            let length = items.raw_len();
            let mut count = 0;
            for pair in items.pairs::<Value, Value>() {
                let (index, _) = pair?;
                ensure!(
                    matches!(index, Value::Integer(i) if i >= 1 && i as usize <= length),
                    "{field} must be a list"
                );
                count += 1;
            }
            ensure!(count == length, "{field} must be a list without gaps");
        }
    }
    let mut keys = Vec::new();
    let mut lists = Vec::new();
    if let Some(list) = data.get::<Option<Table>>("keys")? {
        lists.push(list);
    }
    if let Some(tables) = data.get::<Option<Table>>("key_tables")? {
        for pair in tables.pairs::<Value, Value>() {
            if let (_, Value::Table(list)) = pair? {
                lists.push(list);
            }
        }
    }
    // Serde cannot carry functions, so a bound function becomes its index.
    for list in lists {
        for binding in list.sequence_values::<Value>() {
            if let Value::Table(binding) = binding?
                && let Value::Function(callback) = binding.get::<Value>("action")?
            {
                let action = lua.create_table()?;
                action.set("kind", "KeyCallback")?;
                action.set("value", keys.len())?;
                binding.set("action", action)?;
                keys.push(callback);
            }
        }
    }
    // Config and its nested settings reject unknown fields during deserialization.
    let mut cfg: Config = lua.from_value(Value::Table(data))?;
    ensure!(
        cfg.cursor_blink_rate != Some(0),
        "cursor_blink_rate must be positive"
    );
    for binding in cfg.keys.iter().chain(cfg.key_tables.values().flatten()) {
        super::key_chords(&binding.key, &binding.mods)?;
        if let Action::KeyCallback(index) = binding.action {
            ensure!(index < keys.len(), "unknown action kind KeyCallback");
        }
    }
    let mut handlers = handlers.borrow_mut().take().unwrap();
    handlers.keys = keys;
    if !handlers.user_vars.is_empty()
        || handlers.command_finished.is_some()
        || !handlers.keys.is_empty()
    {
        lua.remove_hook();
        cfg.shell_handlers = ShellHandlers(Some(ShellRuntime { handlers, lua }));
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        use crate::{config::Direction, options::Options};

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
    fn keymap_factories_match_both_spellings_and_decode_every_action() {
        let source = r#"
            local api = require 'laztty'
            local act = api.action
            local args = {
                spawn_command_in_new_tab = {{args={'nu'}}}, spawn_command_in_new_window = {{args={'nu'}}},
                spawn_ssh_in_new_tab = {{host='tab-host'}}, spawn_ssh_in_new_window = {{host='window-host'}},
                search = {'CurrentSelectionOrEmptyString'}, clear_scrollback = {'ScrollbackOnly'},
                copy_to = {'Clipboard'}, paste_from = {'Clipboard'}, scroll_by_prompt = {-1},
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
                    assert(action.kind == pascal and act[pascal](table.unpack(values)).kind == pascal)
                    api.keymap.set('F1', action)
                    count = count + 1
                end
            end
            assert(count == 39)
            return {key_tables={resize={}}}
        "#;
        let cfg = evaluate(Path::new("actions.lua"), source).unwrap();
        assert_eq!(cfg.keys.len(), 39);
    }

    #[test]
    fn lua_profile_applies_settings_and_legacy_bindings() {
        use crate::{
            config::{Action, Direction},
            options::{Background, Options},
        };
        use laztty_core::{ColorOutput, KeyModifiers};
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
            config.window_decorations = 'FULL'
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
            config.show_status_line = true
            config.status_line = {accent='#123456', tab_max_width=30}
            config.initial_cols = 92
            config.initial_rows = 34
            config.default_cursor_style = 'SteadyBar'
            config.cursor_blink_rate = 420
            config.webview = {html='probe.html', columns=10, rows=6}
            config.leader = {key='Space', mods='CTRL', timeout_milliseconds=1000}
            config.keys = {
                {key='F12', action=act.ToggleFullScreen},
                {key='C', mods='CTRL', action=act.CopyOrInterrupt},
            }
            config.key_tables = {resize={
                {key='LeftArrow', action=act.AdjustPaneSize {'Left', 1}},
                {key='RightArrow', action=act.adjust_pane_size('right', 2)},
                {key='=', action=act.AdjustSidebarWidth(2)},
                {key='-', action=act.adjust_sidebar_width(-3)},
                {key='Escape', action=act.PopKeyTable},
            }}
            laztty.keymap.set('<F9>', act.ActivateKeyTable {name='resize', one_shot=false})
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
        assert!(options.synthetic_bold && options.start_maximized && options.show_status_line);
        assert!(!options.resize_only && !options.report_unmodified_auxiliary_buttons);
        assert_eq!(options.initial_grid, (92, 34));
        assert_eq!(options.blink_rate, 420);
        assert_eq!(
            options.cursor_style.terminal(),
            (laztty_core::CursorShape::Beam, false)
        );
        assert_eq!(options.status_line.accent, rgb("#123456"));
        assert_eq!(options.status_line.tab_max_width.get(), 30);
        assert_eq!(options.webview.unwrap().html, dir.path().join("probe.html"));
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
        use crate::config::Direction;

        let cfg = evaluate(
            Path::new("laztty.lua"),
            r#"
            local laztty = require 'laztty'
            local act = laztty.action
            laztty.keymap.set('<C-h>', function(event)
                assert(event.pane_id == 27 and math.type(event.pane_id) == 'integer')
                if event.user_vars.IS_NVIM == 'true' then return nil end
                return act.activate_pane_direction('left')
            end)
            laztty.keymap.set('x', function() while true do end end, { table = 'modal' })
            local config = laztty.config_builder()
            config.keys = {
                { key = 'l', mods = 'CTRL', action = function() return act.spawn_tab() end },
                { key = 'k', mods = 'CTRL', action = function() return 'Up' end },
                { key = 'j', mods = 'CTRL', action = function()
                    return { kind = 'KeyCallback', value = 0 }
                end },
            }
            config.key_tables = {
                direct = { { key = 'y', action = function() return act.pop_key_table() end } },
            }
            return config
            "#,
        )
        .unwrap();
        let index = |key: &str, mods: &str, table: Option<&str>| {
            let bindings = table.map_or(&cfg.keys, |name| &cfg.key_tables[name]);
            let binding = bindings
                .iter()
                .find(|b| b.key == key && b.mods == mods)
                .unwrap();
            let Action::KeyCallback(index) = binding.action else {
                panic!("{key} is not bound to a function");
            };
            index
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
                "local a = require('laztty').action; a.AdjustPaneSize {'Left', 0}; return {}",
                "expected positive cell count",
            ),
            (
                "local a = require('laztty').action; a.AdjustPaneSize {'Left', 1, 2}; return {}",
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
                "return {keys={{key='a', action={kind='KeyCallback', value=0}}}}",
                "unknown action kind KeyCallback",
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
        let guide = include_str!("../../../../guide/docs/config/appearance.md");
        let mut source = String::from(
            "local laztty = require 'laztty'\nlocal config = laztty.config_builder()\n",
        );
        for block in guide.split("```lua").skip(1) {
            source.push_str(block.split_once("```").unwrap().0);
        }
        source.push_str("return config");
        let cfg = super::super::evaluate(Path::new("laztty.lua"), &source).unwrap();
        assert_eq!(cfg.font.as_deref(), Some("Cascadia Mono"));
        assert_eq!(cfg.font_size, Some(13.5));
        assert_eq!(cfg.window_background_opacity, Some(0.85));
        assert!(matches!(
            cfg.win32_system_backdrop,
            Some(super::super::Backdrop::Acrylic)
        ));
        assert_eq!(
            cfg.default_cursor_style.terminal(),
            (laztty_core::CursorShape::Beam, true)
        );
        assert_eq!(cfg.cursor_blink_rate, Some(500));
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

        let cfg = super::super::evaluate(path, "return { colors = { pane_focus_glow = '#1234' } }")
            .unwrap();
        let error = cfg.colors.palette().err().unwrap();
        assert!(error.to_string().contains("expected #RRGGBB"));
    }
}
