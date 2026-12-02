use anyhow::{Context, Result, bail, ensure};
use laztty_core::{Modifiers, Rgb};
use mlua::{Function, Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_prog: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_color_output")]
    pub color_output: Option<laztty_core::ColorOutput>,
    pub font: Option<String>,
    pub font_size: Option<f32>,
    pub window_decorations: Option<Decorations>,
    pub window_background_opacity: Option<f32>,
    pub win32_system_backdrop: Option<Backdrop>,
    pub colors: Colors,
    pub keys: Vec<Binding>,
}

fn deserialize_color_output<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<laztty_core::ColorOutput>, D::Error> {
    use laztty_core::ColorOutput;
    let setting = String::deserialize(deserializer)?;
    match setting.as_str() {
        "auto" => Ok(Some(ColorOutput::Auto)),
        "always" => Ok(Some(ColorOutput::Always)),
        "never" => Ok(Some(ColorOutput::Never)),
        _ => Err(serde::de::Error::custom(
            "color_output expects 'auto', 'always', or 'never'",
        )),
    }
}

#[derive(Deserialize)]
pub enum Decorations {
    #[serde(rename = "RESIZE")]
    Resize,
    #[serde(rename = "TITLE | RESIZE", alias = "TITLE|RESIZE", alias = "FULL")]
    Full,
}

#[derive(Deserialize)]
pub enum Backdrop {
    Acrylic,
    Disable,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    foreground: Option<String>,
    background: Option<String>,
    ansi: Option<[String; 8]>,
    brights: Option<[String; 8]>,
}

#[derive(Default, PartialEq, Eq)]
pub struct Palette {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
}

impl Colors {
    pub fn palette(self) -> Result<Palette> {
        fn rgb(s: &str) -> Result<Rgb> {
            ensure!(
                s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit()),
                "invalid color {s:?}, expected #RRGGBB"
            );
            let n = u32::from_str_radix(&s[1..], 16)?;
            Ok(Rgb {
                r: (n >> 16) as u8,
                g: (n >> 8) as u8,
                b: n as u8,
            })
        }
        let mut palette = Palette {
            foreground: self.foreground.as_deref().map(rgb).transpose()?,
            background: self.background.as_deref().map(rgb).transpose()?,
            ..Default::default()
        };
        for (start, colors) in [(0, self.ansi), (8, self.brights)] {
            if let Some(colors) = colors {
                for (i, color) in colors.into_iter().enumerate() {
                    palette.ansi[start + i] = Some(rgb(&color)?);
                }
            }
        }
        Ok(palette)
    }
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", content = "value")]
pub enum Action {
    CopyTo,
    PasteFrom,
    ScrollByPage(i16),
    ScrollByLine(i16),
    SendString(String),
    CloseCurrentPane(bool),
    ReloadConfiguration,
    DisableDefaultAssignment,
    MinimizeWindow,
    ToggleMaximizeWindow,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    key: String,
    #[serde(default)]
    mods: String,
    action: Action,
}

#[derive(Default)]
pub struct KeyMap(HashMap<(u16, u8), Action>);
impl KeyMap {
    pub fn new(bindings: Vec<Binding>) -> Result<Self> {
        let mut map = HashMap::from([
            ((u16::from(b'C'), 5), Action::CopyTo),
            ((u16::from(b'V'), 5), Action::PasteFrom),
            ((VK_INSERT, 1), Action::PasteFrom),
            ((VK_PRIOR, 1), Action::ScrollByPage(-1)),
            ((VK_NEXT, 1), Action::ScrollByPage(1)),
            ((u16::from(b'R'), 5), Action::ReloadConfiguration),
        ]);
        for binding in bindings {
            let key = binding.key.to_ascii_uppercase();
            let vk = match key.as_str() {
                s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                    u16::from(s.as_bytes()[0])
                }
                "ENTER" => VK_RETURN,
                "TAB" => VK_TAB,
                "ESC" | "ESCAPE" => VK_ESCAPE,
                "SPACE" => VK_SPACE,
                "INSERT" => VK_INSERT,
                "DELETE" => VK_DELETE,
                "HOME" => VK_HOME,
                "END" => VK_END,
                "BACKSPACE" => VK_BACK,
                "PAGEUP" => VK_PRIOR,
                "PAGEDOWN" => VK_NEXT,
                "UPARROW" | "UP" => VK_UP,
                "DOWNARROW" | "DOWN" => VK_DOWN,
                "LEFTARROW" | "LEFT" => VK_LEFT,
                "RIGHTARROW" | "RIGHT" => VK_RIGHT,
                s if s.starts_with('F') => s[1..]
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=24).contains(n))
                    .map(|n| VK_F1 + n - 1)
                    .with_context(|| format!("unsupported key {key:?}"))?,
                _ => bail!("unsupported key {key:?}"),
            };
            let mut mask = 0;
            for m in binding.mods.split('|') {
                mask |= match m.trim().to_ascii_uppercase().as_str() {
                    "" | "NONE" => 0,
                    "SHIFT" => 1,
                    "ALT" => 2,
                    "CTRL" | "CONTROL" => 4,
                    _ => bail!("unsupported modifier {m:?}"),
                };
            }
            if matches!(binding.action, Action::DisableDefaultAssignment) {
                map.remove(&(vk, mask));
            } else {
                map.insert((vk, mask), binding.action);
            }
        }
        Ok(Self(map))
    }
    pub fn lookup(&self, vk: u16, mods: Modifiers) -> Option<&Action> {
        self.0.get(&(
            vk,
            u8::from(mods.shift) | (u8::from(mods.alt) << 1) | (u8::from(mods.ctrl) << 2),
        ))
    }
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".config")))?;
    Some(base.join("laztty").join("laztty.lua"))
}

pub fn evaluate(path: &Path, source: &str, startup: bool) -> Result<Config> {
    let lua = Lua::new();
    let (module, apply): (Table, Function) = lua
        .load(include_str!("api.lua"))
        .set_name("laztty API")
        .eval()?;
    let dir = path.parent().unwrap_or(Path::new("."));
    module.set("config_dir", dir.to_string_lossy().as_ref())?;
    lua.register_module("laztty", module)?;
    let package: Table = lua.globals().get("package")?;
    package.set(
        "path",
        format!("{}/?.lua;{}/?/init.lua", dir.display(), dir.display()),
    )?;
    let data: Table = lua
        .load(source.trim_start_matches('\u{feff}'))
        .set_name(format!("@{}", path.display()))
        .eval()?;
    apply.call::<()>((data.clone(), startup))?;
    let cfg: Config = lua.from_value(Value::Table(data))?;
    if let Some(font) = &cfg.font {
        ensure!(!font.trim().is_empty(), "font must have a family name");
    }
    if let Some(size) = cfg.font_size {
        ensure!(
            size > 0. && size <= 256.,
            "font_size must be positive and at most 256"
        );
    }
    if let Some(opacity) = cfg.window_background_opacity {
        ensure!(
            (0. ..=1.).contains(&opacity),
            "window_background_opacity must be between 0 and 1"
        );
    }
    if let Some(cmd) = &cfg.default_prog {
        ensure!(
            cmd.first().is_some_and(|s| !s.is_empty()),
            "default_prog must include an executable"
        );
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_startup_and_reload_hooks_and_applies_actions() {
        let lua = r##"
local l=require 'laztty'
l.on('config-loaded',function(c) c.font_size=14 end)
l.on('gui-startup',function(c) c.font_size=c.font_size+1 end)
return {colors={background='#123456'},keys={{key='F8',action=l.action.SendString('hello')}}}
"##;
        let path = Path::new("test.lua");
        let cfg = evaluate(path, lua, true).unwrap();
        assert_eq!(cfg.font_size, Some(15.));
        assert_eq!(
            cfg.colors.palette().unwrap().background,
            Some(Rgb {
                r: 0x12,
                g: 0x34,
                b: 0x56
            })
        );
        assert!(
            matches!(KeyMap::new(cfg.keys).unwrap().lookup(VK_F8,Modifiers::default()),Some(Action::SendString(text)) if text=="hello")
        );
        assert_eq!(evaluate(path, lua, false).unwrap().font_size, Some(14.));
    }

    #[test]
    fn rejects_malformed_settings_and_unsupported_actions() {
        for source in [
            "return { typo=true }",
            "return {font_size=-1}",
            "return 7",
            "return { default_prog={} }",
            "return { color_output='force' }",
            "return {keys={{key='F1',action={kind='BadAction'}}}}",
            "local l=require 'laztty'; l.on('typo',function() end); return {}",
        ] {
            assert!(
                evaluate(Path::new("test.lua"), source, true).is_err(),
                "{source}"
            );
        }
    }
}
