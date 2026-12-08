use super::Config;
use anyhow::{Result, ensure};
use mlua::{HookTriggers, Lua, LuaSerdeExt, Table, Value, VmState, chunk::ChunkMode};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn evaluate(path: &Path, source: &str) -> Result<Config> {
    let lua = Lua::new();
    lua.set_memory_limit(32 * 1024 * 1024)?;
    let deadline = Instant::now() + Duration::from_millis(500);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(10_000),
        move |_, _| {
            if Instant::now() >= deadline {
                return Err(mlua::Error::runtime("Lua configuration timed out"));
            }
            Ok(VmState::Continue)
        },
    )?;

    let api: Table = lua
        .load(include_str!("api.lua"))
        .set_name("laztty API")
        .eval()?;
    let finish: mlua::Function = api.get("finish")?;
    api.set("finish", Value::Nil)?;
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
    check_fields(
        &data,
        "config",
        &[
            "default_prog",
            "font",
            "font_size",
            "window_background_opacity",
            "win32_system_backdrop",
            "colors",
            "default_cursor_style",
            "cursor_blink_rate",
            "keys",
            "leader",
            "key_tables",
        ],
    )?;
    if let Some(colors) = data.get::<Option<Table>>("colors")? {
        check_fields(
            &colors,
            "colors",
            &[
                "foreground",
                "background",
                "cursor_fg",
                "cursor_bg",
                "cursor_border",
                "pane_focus_glow",
            ],
        )?;
    }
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
    let cfg: Config = lua.from_value(Value::Table(data))?;
    ensure!(
        cfg.cursor_blink_rate != Some(0),
        "cursor_blink_rate must be positive"
    );
    for binding in cfg.keys.iter().chain(cfg.key_tables.values().flatten()) {
        super::key_chords(&binding.key, &binding.mods)?;
    }
    Ok(cfg)
}

fn check_fields(table: &Table, name: &str, allowed: &[&str]) -> Result<()> {
    for pair in table.clone().pairs::<String, Value>() {
        let (field, _) = pair?;
        ensure!(
            allowed.contains(&field.as_str()),
            "unknown field {name}.{field}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_factories_match_both_spellings_and_decode_every_action() {
        let source = r#"
            local api = require 'laztty'
            local act = api.action
            local args = {
                spawn_command_in_new_tab = {{args={'nu'}}}, spawn_command_in_new_window = {{args={'nu'}}},
                search = {'CurrentSelectionOrEmptyString'}, clear_scrollback = {'ScrollbackOnly'},
                copy_to = {'Clipboard'}, paste_from = {'Clipboard'}, scroll_by_prompt = {-1},
                scroll_by_page = {1}, scroll_by_line = {3}, send_string = {'hello'},
                split_pane = {{direction='right'}}, activate_pane_direction = {'Left'},
                adjust_pane_size = {'down',2}, activate_tab_relative = {-1}, activate_tab = {-1},
                close_current_tab = {{confirm=false}}, close_current_pane = {{confirm=true}},
                activate_key_table = {{name='resize',one_shot=true}},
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
            assert(count == 35)
            return {key_tables={resize={}}}
        "#;
        let cfg = evaluate(Path::new("actions.lua"), source).unwrap();
        assert_eq!(cfg.keys.len(), 35);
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
