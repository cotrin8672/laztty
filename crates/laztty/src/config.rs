use anyhow::Result;
use laztty_session::{Direction, SshHost};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

mod colors;
mod keymap;
mod script;
#[cfg(test)]
mod tests;

pub use self::colors::{Appearance, ExtendedPalette, Palette, Theme, ThemeChoice};
#[cfg(test)]
pub(crate) use self::colors::{LAZTTY_DARK, LAZTTY_LIGHT};
pub use self::keymap::{KeyMap, KeyTableActivation};
pub(crate) use self::keymap::{PrintableShortcut, Shortcut};
pub(crate) use self::keymap::{chord_pressed, direct_over_webview, page_prefix};
pub(crate) use self::script::{
    KeyResult, PollOutcome, ResumeChoice, ResumeReview, ScriptPane, ScriptProgress, ScriptTab,
    ScriptView, ShellHandlers,
};
pub(crate) use crate::color::parse_rgb;

pub(crate) const SHELL_CALLBACKS_PER_WAKE: usize = 16;
pub(crate) const SHELL_CALLBACK_BUDGET: Duration = Duration::from_millis(4);

pub struct Config {
    pub default_prog: Vec<String>,
    pub shell_env: std::collections::BTreeMap<String, String>,
    pub terminal_settings: laztty_terminal_api::TerminalSettings,
    pub program_resume: ProgramResume,
    pub launch_menu: Vec<LaunchCommand>,
    pub color_output: laztty_terminal_api::ColorOutput,
    pub font: Option<String>,
    pub font_size: f32,
    pub font_zoom_factor: f64,
    pub synthetic_bold: bool,
    pub ligatures: bool,
    pub window_decorations: Decorations,
    pub window_background_opacity: Option<f32>,
    pub backdrop_toggle_opacity: f32,
    pub win32_system_backdrop: Backdrop,
    pub theme: ThemeChoice,
    pub clipboard_read: ClipboardReadPolicy,
    pub copy_on_select: bool,
    pub clipboard_write: bool,
    pub keymap: KeyMap,
    pub report_unmodified_auxiliary_buttons: bool,
    pub wheel_scroll_lines: u16,
    pub start_maximized: bool,
    pub webview_prewarm: bool,
    pub webview_keep_alive_seconds: Option<u16>,
    pub disable_motion: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub sidebar_width: Option<u16>,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub default_cursor_style: CursorStyle,
    pub cursor_blink_rate: u32,
    pub cursor_jump_trail: bool,
    pub kitty_graphics: laztty_terminal_api::KittyGraphicsOptions,
    pub(crate) shell_handlers: ShellHandlers,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_prog: vec!["nu".into()],
            shell_env: Default::default(),
            terminal_settings: Default::default(),
            program_resume: Default::default(),
            launch_menu: Vec::new(),
            color_output: laztty_terminal_api::ColorOutput::Always,
            font: Some("UDEV Gothic 35NFLG".into()),
            font_size: 11.,
            font_zoom_factor: 1.1,
            synthetic_bold: true,
            ligatures: true,
            window_decorations: Decorations::Resize,
            window_background_opacity: None,
            backdrop_toggle_opacity: 0.7,
            win32_system_backdrop: Backdrop::Acrylic,
            theme: ThemeChoice::default(),
            clipboard_read: Default::default(),
            copy_on_select: true,
            clipboard_write: true,
            keymap: KeyMap::default(),
            report_unmodified_auxiliary_buttons: false,
            wheel_scroll_lines: 3,
            start_maximized: true,
            webview_prewarm: false,
            webview_keep_alive_seconds: None,
            disable_motion: false,
            status_line: Default::default(),
            sidebar_width: None,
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
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardReadPolicy {
    /// Ask in a dialog for each query.
    #[default]
    Ask,
    /// Answer without asking.
    Allow,
    /// Never answer.
    Deny,
}

#[derive(Default, Clone, Copy)]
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

/// `shell.resume`. `auto` implies `enabled`; a resume function keeps `auto`
/// off and decides each candidate in the recovering window.
#[derive(Default)]
pub struct ProgramResume {
    pub enabled: bool,
    pub auto: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Decorations {
    Full,
    Resize,
}

pub enum Backdrop {
    Acrylic,
    Disable,
}

#[derive(Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub label: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SshLaunch {
    pub host: SshHost,
}

pub(crate) enum LaunchTarget<'a> {
    Command(&'a LaunchCommand),
    Ssh(&'a SshHost),
}

#[derive(Clone, PartialEq, Eq)]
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
    /// None toggles the requested state.
    SetSidebarOpen(Option<bool>),
    ActivateTabRelative(i32),
    ActivateTab(isize),
    ActivateTabById(u64),
    CloseCurrentTab(bool),
    CloseTabById {
        id: u64,
        confirm: bool,
    },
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
    /// A TypeScript function bound to a key, by its index in the loaded configuration.
    KeyCallback(usize),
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

pub(crate) const MAX_CONFIG_BYTES: usize = 1024 * 1024;

pub(crate) type ConfigFiles = Vec<(PathBuf, Vec<u8>)>;

pub(crate) struct ConfigEvaluation {
    pub(crate) result: Result<(Config, ConfigFiles)>,
    pub(crate) watch_paths: Vec<PathBuf>,
}

#[cfg(test)]
pub fn evaluate(path: &Path, source: &str) -> Result<Config> {
    evaluate_with_files(path, source)
        .result
        .map(|(config, _)| config)
}

pub(crate) fn evaluate_with_files(path: &Path, source: &str) -> ConfigEvaluation {
    let raw_source = source.to_owned();
    let source = source.trim_start_matches('\u{feff}');
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if extension.eq_ignore_ascii_case("lua") {
        return ConfigEvaluation {
            result: Err(anyhow::anyhow!(
                "laztty.lua is no longer supported; move your settings to laztty.ts"
            )),
            watch_paths: vec![script::load::entry_watch_path(path)],
        };
    }
    if !(extension.eq_ignore_ascii_case("ts") || extension.eq_ignore_ascii_case("tsx")) {
        return ConfigEvaluation {
            result: Err(anyhow::anyhow!("expected a .ts or .tsx configuration file")),
            watch_paths: vec![script::load::entry_watch_path(path)],
        };
    }
    if source.len() > MAX_CONFIG_BYTES {
        return ConfigEvaluation {
            result: Err(anyhow::anyhow!(
                "configuration file exceeds 1 MiB: {}",
                path.display()
            )),
            watch_paths: vec![script::load::entry_watch_path(path)],
        };
    }
    if source.trim().is_empty() {
        let file = script::load::entry_watch_path(path);
        return ConfigEvaluation {
            result: Ok((
                Config::default(),
                vec![(file.clone(), raw_source.into_bytes())],
            )),
            watch_paths: vec![file],
        };
    }
    let (result, watch_paths) = script::evaluate(path, source);
    let result = result.map(|(cfg, mut files)| {
        if let Some(entry) = files.first_mut() {
            entry.1 = raw_source.into_bytes();
        }
        (cfg, files)
    });
    ConfigEvaluation {
        result,
        watch_paths,
    }
}
