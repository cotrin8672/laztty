use anyhow::{Result, ensure};
use laztty_session::{Direction, SshHost};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

mod colors;
mod keymap;
mod script;
#[cfg(test)]
mod tests;

pub(crate) use self::colors::parse_rgb;
pub use self::colors::{Colors, Palette};
pub use self::keymap::{KeyMap, KeyTableActivation};
pub(crate) use self::keymap::{PrintableShortcut, Shortcut};
pub(crate) use self::keymap::{chord_pressed, direct_over_webview, page_prefix};
pub(crate) use self::script::{KeyResult, ResumeReview, ShellHandlers};

pub(crate) const SHELL_CALLBACKS_PER_WAKE: usize = 16;
pub(crate) const SHELL_CALLBACK_BUDGET: Duration = Duration::from_millis(4);

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_prog: Vec<String>,
    #[serde(deserialize_with = "deserialize_program_resume")]
    pub program_resume: ProgramResume,
    pub launch_menu: Vec<LaunchCommand>,
    #[serde(deserialize_with = "deserialize_color_output")]
    pub color_output: laztty_terminal_api::ColorOutput,
    pub font: Option<String>,
    pub font_size: f32,
    pub font_zoom_factor: f64,
    pub synthetic_bold: bool,
    pub window_decorations: Decorations,
    pub window_background_opacity: Option<f32>,
    pub backdrop_toggle_opacity: f32,
    pub win32_system_backdrop: Backdrop,
    pub colors: Colors,
    pub clipboard_read: ClipboardReadPolicy,
    #[serde(skip)]
    pub keymap: KeyMap,
    pub report_unmodified_auxiliary_buttons: bool,
    pub start_maximized: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub default_cursor_style: CursorStyle,
    pub cursor_blink_rate: u32,
    pub cursor_jump_trail: bool,
    pub kitty_graphics: laztty_terminal_api::KittyGraphicsOptions,
    #[serde(skip)]
    pub(crate) shell_handlers: ShellHandlers,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_prog: vec!["nu".into()],
            program_resume: Default::default(),
            launch_menu: Vec::new(),
            color_output: laztty_terminal_api::ColorOutput::Always,
            font: Some("UDEV Gothic 35NFLG".into()),
            font_size: 11.,
            font_zoom_factor: 1.1,
            synthetic_bold: true,
            window_decorations: Decorations::Resize,
            window_background_opacity: None,
            backdrop_toggle_opacity: 0.7,
            win32_system_backdrop: Backdrop::Acrylic,
            colors: Colors::default(),
            clipboard_read: Default::default(),
            keymap: KeyMap::default(),
            report_unmodified_auxiliary_buttons: false,
            start_maximized: true,
            status_line: Default::default(),
            initial_cols: 80,
            initial_rows: 25,
            default_cursor_style: Default::default(),
            cursor_blink_rate: 500,
            cursor_jump_trail: false,
            kitty_graphics: Default::default(),
            shell_handlers: Default::default(),
        }
    }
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
) -> std::result::Result<laztty_terminal_api::ColorOutput, D::Error> {
    use laztty_terminal_api::ColorOutput;
    let setting = String::deserialize(deserializer)?;
    match setting.as_str() {
        "auto" => Ok(ColorOutput::Auto),
        "always" => Ok(ColorOutput::Always),
        "never" => Ok(ColorOutput::Never),
        _ => Err(serde::de::Error::custom(
            "color_output expects 'auto', 'always', or 'never'",
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, clap::ValueEnum)]
pub enum Decorations {
    #[serde(rename = "TITLE|RESIZE")]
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
    CloseCurrentPane(bool),
    ReloadConfiguration,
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
    let folder = base.join("laztty");
    let ts = folder.join("laztty.ts");
    if ts.is_file() {
        return Some(ts);
    }
    let tsx = folder.join("laztty.tsx");
    if tsx.is_file() {
        return Some(tsx);
    }
    Some(ts)
}

#[cfg(test)]
pub fn evaluate(path: &Path, source: &str) -> Result<Config> {
    evaluate_with_files(path, source).map(|(config, _)| config)
}

pub(crate) fn evaluate_with_files(
    path: &Path,
    source: &str,
) -> Result<(Config, Vec<(PathBuf, String)>)> {
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if extension.eq_ignore_ascii_case("lua") {
        anyhow::bail!("laztty.lua is no longer supported; move your settings to laztty.ts");
    }
    ensure!(
        extension.eq_ignore_ascii_case("ts") || extension.eq_ignore_ascii_case("tsx"),
        "expected a .ts or .tsx configuration file"
    );
    let raw_source = source.to_owned();
    let source = source.trim_start_matches('\u{feff}');
    if source.trim().is_empty() {
        let file = std::path::absolute(path)?;
        return Ok((Config::default(), vec![(file, raw_source)]));
    }
    let (cfg, mut files) = script::evaluate(path, source)?;
    if let Some(entry) = files.first_mut() {
        entry.1 = raw_source;
    }
    ensure!(
        (2..=32767).contains(&cfg.initial_cols),
        "window.cols must be between 2 and 32767"
    );
    ensure!(
        (1..=32767).contains(&cfg.initial_rows),
        "window.rows must be between 1 and 32767"
    );
    if let Some(font) = &cfg.font {
        ensure!(
            !font.trim().is_empty(),
            "font.family must have a family name"
        );
    }
    ensure!(
        cfg.font_size > 0. && cfg.font_size <= 256.,
        "font.size must be positive and at most 256"
    );
    ensure!(
        (1.01..=2.).contains(&cfg.font_zoom_factor),
        "font.zoomFactor must be between 1.01 and 2"
    );
    for (name, opacity) in [
        ("window.opacity", cfg.window_background_opacity),
        ("window.toggleOpacity", Some(cfg.backdrop_toggle_opacity)),
    ] {
        ensure!(
            opacity.is_none_or(|value| (0. ..=1.).contains(&value)),
            "{name} must be between 0 and 1"
        );
    }
    ensure!(
        cfg.default_prog.first().is_some_and(|s| !s.is_empty()),
        "shell.program must include an executable"
    );
    ensure!(
        cfg.cursor_blink_rate != 0,
        "cursor.blinkInterval must be positive"
    );
    ensure!(
        (1..=256).contains(&cfg.kitty_graphics.image_storage_mib),
        "images.storageMiB must be between 1 and 256"
    );
    for entry in cfg
        .launch_menu
        .iter()
        .chain(
            cfg.keymap
                .bindings()
                .filter_map(|binding| match &binding.action {
                    Action::SpawnCommandInNewWindow(command)
                    | Action::SpawnCommandInNewTab(command) => Some(command),
                    _ => None,
                }),
        )
    {
        ensure!(
            entry.args.first().is_some_and(|s| !s.trim().is_empty()),
            "launch command must include an executable"
        );
    }
    Ok((cfg, files))
}
