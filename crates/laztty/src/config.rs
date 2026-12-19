use anyhow::{Context, Result, ensure};
use laztty_session::{Direction, SshHost};
use serde::Deserialize;
use std::{
    collections::HashMap,
    num::NonZeroU16,
    path::{Component, Path, PathBuf},
    time::Duration,
};

mod colors;
mod keymap;
mod lua;
#[cfg(test)]
mod tests;

pub(crate) use self::colors::parse_rgb;
pub use self::colors::{Colors, Palette};
use self::keymap::key_chords;
pub use self::keymap::{Binding, KeyMap, KeyTableActivation, Leader};
pub(crate) use self::keymap::{PrintableShortcut, Shortcut};
pub(crate) use self::lua::ShellHandlers;

pub(crate) const SHELL_CALLBACKS_PER_WAKE: usize = 16;
pub(crate) const SHELL_CALLBACK_BUDGET: Duration = Duration::from_millis(4);

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_prog: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_program_resume")]
    pub program_resume: ProgramResume,
    pub launch_menu: Vec<LaunchCommand>,
    #[serde(deserialize_with = "deserialize_color_output")]
    pub color_output: Option<laztty_terminal_api::ColorOutput>,
    pub font: Option<String>,
    pub font_size: Option<f32>,
    pub font_zoom_factor: Option<f64>,
    pub synthetic_bold: bool,
    pub window_decorations: Option<Decorations>,
    pub window_background_opacity: Option<f32>,
    pub backdrop_toggle_opacity: Option<f32>,
    pub win32_system_backdrop: Option<Backdrop>,
    pub colors: Colors,
    pub clipboard_read: ClipboardReadPolicy,
    pub keys: Vec<Binding>,
    pub key_tables: HashMap<String, Vec<Binding>>,
    pub leader: Option<Leader>,
    pub report_unmodified_auxiliary_buttons: Option<bool>,
    pub start_maximized: bool,
    /// Retained for Lua configuration compatibility under `deny_unknown_fields`;
    /// ignored by the renderer after the bottom status bar was removed.
    #[allow(dead_code)]
    pub show_status_line: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub webview: Option<GridWebViewConfig>,
    pub initial_cols: Option<u16>,
    pub initial_rows: Option<u16>,
    pub default_cursor_style: CursorStyle,
    pub cursor_blink_rate: Option<u32>,
    pub kitty_graphics: laztty_terminal_api::KittyGraphicsOptions,
    #[serde(skip)]
    pub(crate) shell_handlers: ShellHandlers,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridWebViewConfig {
    pub html: PathBuf,
    #[serde(default)]
    pub column: u16,
    #[serde(default)]
    pub row: u16,
    pub columns: NonZeroU16,
    pub rows: NonZeroU16,
}

/// Whether a program in the focused pane may read the clipboard with OSC 52.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardReadPolicy {
    /// Ask in a dialog for each query.
    #[default]
    Ask,
    /// Answer without asking.
    Allow,
    /// Never answer.
    Deny,
}

#[derive(Default, Clone, Copy, Deserialize)]
pub enum CursorStyle {
    #[default]
    BlinkingBlock,
    SteadyBlock,
    BlinkingBar,
    SteadyBar,
    BlinkingUnderline,
    SteadyUnderline,
}

impl CursorStyle {
    pub fn terminal(self) -> (laztty_terminal_api::CursorShape, bool) {
        use laztty_terminal_api::CursorShape::*;
        match self {
            Self::BlinkingBlock => (Block, true),
            Self::SteadyBlock => (Block, false),
            Self::BlinkingBar => (Beam, true),
            Self::SteadyBar => (Beam, false),
            Self::BlinkingUnderline => (Underline, true),
            Self::SteadyUnderline => (Underline, false),
        }
    }
}

#[derive(Default)]
pub struct ProgramResume {
    pub enabled: bool,
    pub rules: Vec<crate::session_wire::ProgramRule>,
}

fn deserialize_program_resume<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<ProgramResume, D::Error> {
    use crate::session_wire::{ProgramArgument, ProgramRule};
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Setting {
        mode: String,
        rules: Option<Vec<Rule>>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Rule {
        executable: String,
        args: Vec<Arg>,
        cwd_under: String,
    }
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum Arg {
        Literal(String),
        Pattern { r#type: String },
    }
    let setting = Setting::deserialize(deserializer)?;
    let mut result = ProgramResume::default();
    match (setting.mode.as_str(), setting.rules) {
        ("off", None) => (),
        ("ask", None) => result.enabled = true,
        ("allowlist", Some(rules)) if rules.len() <= 64 => {
            result.enabled = true;
            for rule in rules {
                if !Path::new(&rule.executable).is_absolute()
                    || !Path::new(&rule.cwd_under).is_absolute()
                    || rule.args.len() >= 64
                {
                    return Err(D::Error::custom(
                        "program_resume requires absolute executable and cwd_under and at most 63 args",
                    ));
                }
                let args = rule
                    .args
                    .into_iter()
                    .map(|arg| match arg {
                        Arg::Literal(text) => Ok(ProgramArgument::Literal(text)),
                        Arg::Pattern { r#type } if r#type == "uuid" => Ok(ProgramArgument::Uuid),
                        _ => Err(D::Error::custom("unsupported program argument type")),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                result.rules.push(ProgramRule {
                    image: rule.executable,
                    args,
                    cwd_under: rule.cwd_under,
                });
            }
        }
        _ => {
            return Err(D::Error::custom(
                "program_resume expects 'ask', 'off', or 'allowlist' with up to 64 rules",
            ));
        }
    }
    Ok(result)
}

fn deserialize_color_output<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<laztty_terminal_api::ColorOutput>, D::Error> {
    use laztty_terminal_api::ColorOutput;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, clap::ValueEnum)]
pub enum Decorations {
    #[serde(rename = "TITLE | RESIZE", alias = "TITLE|RESIZE", alias = "FULL")]
    Full,
    #[serde(rename = "RESIZE")]
    Resize,
}

#[derive(Deserialize)]
pub enum Backdrop {
    Acrylic,
    Disable,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LaunchCommand {
    pub label: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SshLaunch {
    pub host: SshHost,
}

pub(crate) enum LaunchTarget<'a> {
    Command(&'a LaunchCommand),
    Ssh(&'a SshHost),
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value")]
pub enum Action {
    ShowLauncher,
    SpawnTab,
    SpawnCommandInNewTab(LaunchCommand),
    SpawnSshInNewTab(SshLaunch),
    SpawnWindow,
    SpawnCommandInNewWindow(LaunchCommand),
    SpawnSshInNewWindow(SshLaunch),
    Search,
    ClearScrollback,
    ActivateCommandPalette,
    ActivateCopyMode,
    CopyTo,
    PasteFrom,
    ScrollByPrompt(i16),
    ScrollByPage(i16),
    ScrollByLine(i16),
    SendString(String),
    SplitPane(Direction),
    ActivatePaneDirection(Direction),
    AdjustPaneSize(Direction, u16),
    /// Widen (positive) or narrow (negative) this window's tab sidebar by columns.
    AdjustSidebarWidth(i16),
    ActivateTabRelative(i32),
    ActivateTab(#[serde(deserialize_with = "deserialize_tab_index")] isize),
    CloseCurrentTab(bool),
    ActivateKeyTable(KeyTableActivation),
    PopKeyTable,
    ReleaseWebViewFocus,
    AllowOrzmaApc,
    RevokeOrzmaApc,
    CloseCurrentPane(bool),
    ReloadConfiguration,
    DisableDefaultAssignment,
    MinimizeWindow,
    ToggleMaximizeWindow,
    CopyOrInterrupt,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize,
    ToggleFullScreen,
    ToggleBackdrop,
    SetCursorColor {
        color: Option<String>,
    },
    /// A Lua function bound to a key, by its index in the loaded configuration.
    KeyCallback(usize),
}

fn deserialize_tab_index<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<isize, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum TabIndex {
        Number(isize),
        BigInt(String),
    }
    match TabIndex::deserialize(deserializer)? {
        TabIndex::Number(value) => Ok(value),
        TabIndex::BigInt(value) => value.parse().map_err(serde::de::Error::custom),
    }
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(".config")))?;
    Some(base.join("laztty").join("laztty.lua"))
}

pub fn bundled() -> Result<Config> {
    Ok(serde_json::from_str(include_str!("config/defaults.json"))?)
}

pub fn evaluate(path: &Path, source: &str) -> Result<Config> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lua")),
        "expected a .lua configuration file"
    );
    let mut cfg = lua::evaluate(path, source)?;
    if let Some(cols) = cfg.initial_cols {
        ensure!(
            (2..=32767).contains(&cols),
            "initial_cols must be between 2 and 32767"
        );
    }
    if let Some(rows) = cfg.initial_rows {
        ensure!(
            (1..=32767).contains(&rows),
            "initial_rows must be between 1 and 32767"
        );
    }
    if let Some(font) = &cfg.font {
        ensure!(!font.trim().is_empty(), "font must have a family name");
    }
    if let Some(size) = cfg.font_size {
        ensure!(
            size > 0. && size <= 256.,
            "font_size must be positive and at most 256"
        );
    }
    if let Some(factor) = cfg.font_zoom_factor {
        ensure!(
            (1.01..=2.).contains(&factor),
            "font_zoom_factor must be between 1.01 and 2"
        );
    }
    if let Some(opacity) = cfg.window_background_opacity {
        ensure!(
            (0. ..=1.).contains(&opacity),
            "window_background_opacity must be between 0 and 1"
        );
    }
    if let Some(opacity) = cfg.backdrop_toggle_opacity {
        ensure!(
            (0. ..=1.).contains(&opacity),
            "backdrop_toggle_opacity must be between 0 and 1"
        );
    }
    if let Some(webview) = &mut cfg.webview {
        let html = &webview.html;
        let relative =
            !html.has_root() && !matches!(html.components().next(), Some(Component::Prefix(_)));
        ensure!(
            (html.is_absolute() || relative)
                && !html.components().any(|part| matches!(
                    part,
                    Component::Normal(name) if name.as_encoded_bytes().contains(&b':')
                ))
                && html.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
                }),
            "webview.html must be a local .html or .htm file path"
        );
        let directory = path.parent().context("config path has no parent")?;
        webview.html = std::path::absolute(directory.join(html)).context("resolve webview.html")?;
    }
    if let Some(cmd) = &cfg.default_prog {
        ensure!(
            cmd.first().is_some_and(|s| !s.is_empty()),
            "default_prog must include an executable"
        );
    }
    for entry in cfg.launch_menu.iter().chain(
        cfg.keys
            .iter()
            .chain(cfg.key_tables.values().flatten())
            .filter_map(|binding| match &binding.action {
                Action::SpawnCommandInNewWindow(command)
                | Action::SpawnCommandInNewTab(command) => Some(command),
                _ => None,
            }),
    ) {
        ensure!(
            entry.args.first().is_some_and(|s| !s.trim().is_empty()),
            "launch command must include an executable"
        );
    }
    Ok(cfg)
}
