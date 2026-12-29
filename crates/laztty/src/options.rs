mod cli;
#[cfg(test)]
mod tests;

pub use self::cli::help;
pub(crate) use self::cli::{ChildArgs, WindowArgs, extract_window_args};

use self::cli::{Cli, ParsedArgs};
use crate::config::{self, KeyMap, Palette};
use crate::session_wire::LaunchStyle;
use anyhow::{Context, Result, ensure};
use clap::{CommandFactory, FromArgMatches, ValueEnum, error::ErrorKind};
use laztty_session::SshHost;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Background {
    Opaque,
    Transparent,
    Acrylic,
}

pub struct Options {
    pub background: Background,
    pub opacity: f32,
    pub backdrop_toggle_opacity: f32,
    pub command: Vec<String>,
    pub ssh_host: Option<SshHost>,
    pub default_command: Vec<String>,
    pub shell_env: std::collections::BTreeMap<String, String>,
    pub terminal_settings: laztty_terminal_api::TerminalSettings,
    pub program_resume: bool,
    /// `shell.resume: "auto"`.
    pub resume_auto: bool,
    pub cwd: PathBuf,
    pub window_args: Vec<String>,
    pub launch_menu: Vec<config::LaunchCommand>,
    pub color_output: laztty_terminal_api::ColorOutput,
    pub font: Option<String>,
    pub font_size: f32,
    pub font_zoom_factor: f64,
    pub synthetic_bold: bool,
    pub ligatures: bool,
    pub resize_only: bool,
    pub keys: KeyMap,
    pub clipboard_read: config::ClipboardReadPolicy,
    pub copy_on_select: bool,
    pub clipboard_write: bool,
    pub report_unmodified_auxiliary_buttons: bool,
    pub wheel_scroll_lines: u16,
    pub theme: config::ThemeChoice,
    /// The system appearance that picked the theme of a light/dark pair.
    pub appearance: config::Appearance,
    pub palette: Palette,
    pub config_path: Option<PathBuf>,
    pub config_text: Option<String>,
    config_files: Vec<(PathBuf, String)>,
    /// Watched paths that are symbolic links (or pass through one) to a file
    /// in `config_files`, with the file each led to when loaded.
    config_links: Vec<(PathBuf, PathBuf)>,
    config_watch: Vec<PathBuf>,
    default_config_path: Option<PathBuf>,
    pub(crate) config_error: Option<String>,
    pub start_maximized: bool,
    pub webview_prewarm: bool,
    pub webview_keep_alive_seconds: Option<u16>,
    pub disable_motion: bool,
    #[allow(dead_code)]
    pub status_line: crate::status_line::StatusLineOptions,
    pub sidebar_width: Option<u16>,
    pub initial_grid: (u16, u16),
    pub cursor_style: config::CursorStyle,
    pub blink_rate: u32,
    pub cursor_jump_trail: bool,
    pub kitty_graphics: laztty_terminal_api::KittyGraphicsOptions,
    pub(crate) shell_handlers: config::ShellHandlers,
    pub(crate) resume_review: Option<config::ResumeReview>,
    parsed: ParsedArgs,
}

impl Options {
    /// Returns None when the caller should print command-line help.
    pub fn parse(args: impl Iterator<Item = String>) -> Result<Option<Self>> {
        Self::load_with_default_path(args, config::default_path())
    }

    pub(crate) fn from_window_and_child(
        window: WindowArgs,
        child: ChildArgs,
        command: Vec<String>,
        window_args: Vec<String>,
    ) -> Result<Self> {
        Self::build(
            ParsedArgs {
                window,
                child,
                command,
                window_args,
            },
            config::default_path(),
            None,
        )
    }

    pub(crate) fn from_window(window: WindowArgs, window_args: Vec<String>) -> Result<Self> {
        Self::from_window_and_child(window, ChildArgs::default(), Vec::new(), window_args)
    }

    #[cfg(test)]
    pub(crate) fn reload(&self) -> Result<Self> {
        self.reload_observed().0
    }

    pub(crate) fn reload_observed(&self) -> (Result<Self>, Vec<PathBuf>) {
        Self::build_observed(self.parsed.clone(), self.reload_base(), None)
    }

    fn reload_base(&self) -> Option<PathBuf> {
        if self.default_config_path.is_some() {
            self.default_config_path.clone()
        } else {
            self.config_path.clone().or_else(config::default_path)
        }
    }

    #[cfg(test)]
    pub(crate) fn reload_with_source(&self, config_text: Option<String>) -> Result<Self> {
        Self::build(self.parsed.clone(), self.reload_base(), Some(config_text))
    }

    #[cfg(test)]
    pub(crate) fn read_config_source(&self) -> Result<Option<String>> {
        let Some(path) = &self.config_path else {
            return Ok(None);
        };
        let explicit = self.parsed.window.config_file.is_some();
        read_config_file(path, explicit)
    }

    pub(crate) fn load_with_default_path(
        args: impl Iterator<Item = String>,
        config_path: Option<PathBuf>,
    ) -> Result<Option<Self>> {
        let mut parser = Cli::command();
        let matches =
            match parser.try_get_matches_from_mut(std::iter::once("laztty".into()).chain(args)) {
                Ok(matches) => matches,
                Err(error) if error.kind() == ErrorKind::DisplayHelp => return Ok(None),
                Err(error) => return Err(error.into()),
            };
        let window_args = extract_window_args(&matches);
        let Cli {
            window,
            child,
            command,
        } = Cli::from_arg_matches(&matches)?;
        Ok(Some(Self::build(
            ParsedArgs {
                window,
                child,
                command,
                window_args,
            },
            config_path,
            None,
        )?))
    }

    fn build(
        parsed: ParsedArgs,
        config_path: Option<PathBuf>,
        preloaded_text: Option<Option<String>>,
    ) -> Result<Self> {
        Self::build_observed(parsed, config_path, preloaded_text).0
    }

    fn build_observed(
        parsed: ParsedArgs,
        config_path: Option<PathBuf>,
        preloaded_text: Option<Option<String>>,
    ) -> (Result<Self>, Vec<PathBuf>) {
        let mut watch_paths = Vec::new();
        let result = Self::try_build(parsed, config_path, preloaded_text, &mut watch_paths);
        (result, watch_paths)
    }

    fn try_build(
        parsed: ParsedArgs,
        config_path: Option<PathBuf>,
        preloaded_text: Option<Option<String>>,
        watch_paths: &mut Vec<PathBuf>,
    ) -> Result<Self> {
        let WindowArgs {
            background,
            opacity,
            font,
            font_size,
            decorations,
            config_file,
            no_config,
        } = parsed.window.clone();
        let ChildArgs { cwd, ssh_host } = parsed.child.clone();
        let mut command = parsed.command.clone();
        let window_args = parsed.window_args.clone();
        let cwd = cwd.unwrap_or(std::env::current_dir()?);
        let explicit = config_file.is_some();
        let selection = select_config(config_file, no_config, config_path, watch_paths);
        let config_path = selection.path;
        let loaded = load_config(
            config_path.as_deref(),
            explicit,
            preloaded_text,
            watch_paths,
        )?;
        let cfg = loaded.config;
        let config_text = loaded.text;
        let config_files = loaded.files;
        let config_error = selection.legacy_lua.then(|| {
            "laztty.lua is no longer supported; move your settings to laztty.ts".to_owned()
        });
        let tint = opacity.or(cfg.window_background_opacity);
        let background = background.unwrap_or_else(|| match cfg.win32_system_backdrop {
            config::Backdrop::Acrylic => Background::Acrylic,
            config::Backdrop::Disable if tint.is_some_and(|alpha| alpha < 1.) => {
                Background::Transparent
            }
            config::Backdrop::Disable => Background::Opaque,
        });
        let opacity = if background == Background::Opaque {
            opacity.unwrap_or(1.)
        } else {
            tint.unwrap_or(0.)
        };
        ensure!(
            background != Background::Opaque || opacity == 1.0,
            "opaque background requires opacity 1"
        );
        let default_command = default_command(cfg.default_prog, nu_available);
        if let Some(host) = &ssh_host {
            command = host.command();
        } else if command.is_empty() {
            command.clone_from(&default_command);
        }
        let appearance = system_appearance();
        let location = || {
            format!(
                "load {}",
                config_path
                    .as_deref()
                    .unwrap_or(std::path::Path::new("laztty.ts"))
                    .display()
            )
        };
        cfg.kitty_graphics.validate().with_context(location)?;
        Ok(Self {
            background,
            opacity,
            backdrop_toggle_opacity: cfg.backdrop_toggle_opacity,
            command,
            ssh_host,
            default_command,
            shell_env: cfg.shell_env,
            terminal_settings: cfg.terminal_settings,
            program_resume: cfg.program_resume.enabled,
            resume_auto: cfg.program_resume.auto,
            cwd,
            window_args,
            launch_menu: cfg.launch_menu,
            color_output: cfg.color_output,
            font: font.or(cfg.font),
            font_size: font_size.unwrap_or(cfg.font_size),
            font_zoom_factor: cfg.font_zoom_factor,
            synthetic_bold: cfg.synthetic_bold,
            ligatures: cfg.ligatures,
            resize_only: !matches!(
                decorations.unwrap_or(cfg.window_decorations),
                config::Decorations::Full
            ),
            keys: cfg.keymap,
            clipboard_read: cfg.clipboard_read,
            copy_on_select: cfg.copy_on_select,
            clipboard_write: cfg.clipboard_write,
            report_unmodified_auxiliary_buttons: cfg.report_unmodified_auxiliary_buttons,
            wheel_scroll_lines: cfg.wheel_scroll_lines,
            palette: cfg.theme.theme(appearance).palette(),
            appearance,
            theme: cfg.theme,
            config_path,
            config_text,
            config_links: linked_config_files(watch_paths, &config_files),
            config_files,
            config_watch: watch_paths.clone(),
            default_config_path: selection.default_path,
            config_error,
            start_maximized: cfg.start_maximized,
            webview_prewarm: cfg.webview_prewarm,
            webview_keep_alive_seconds: cfg.webview_keep_alive_seconds,
            disable_motion: cfg.disable_motion,
            status_line: cfg.status_line,
            sidebar_width: cfg.sidebar_width,
            initial_grid: (cfg.initial_cols, cfg.initial_rows),
            cursor_style: cfg.default_cursor_style,
            blink_rate: cfg.cursor_blink_rate,
            cursor_jump_trail: cfg.cursor_jump_trail,
            kitty_graphics: cfg.kitty_graphics,
            shell_handlers: cfg.shell_handlers,
            resume_review: None,
            parsed,
        })
    }

    pub(crate) fn launch_style(&self) -> LaunchStyle {
        let (cursor, cursor_blinking) = self.cursor_style.terminal();
        let palette = &self.palette;
        LaunchStyle {
            foreground: palette.foreground,
            background: palette.background,
            ansi: palette.ansi,
            generate_extended: palette.generate_extended,
            cursor,
            cursor_blinking,
            cursor_foreground: palette.cursor_fg,
            cursor_background: palette.cursor_bg,
            cursor_border: palette.cursor_border,
        }
    }

    pub fn config_is_unchanged(&self) -> bool {
        if let Some(default_ts) = &self.default_config_path {
            let tsx = default_ts.with_extension("tsx");
            let desired = if default_ts.is_file() {
                default_ts.clone()
            } else if tsx.is_file() {
                tsx
            } else {
                default_ts.clone()
            };
            if self.config_path.as_ref() != Some(&desired) {
                return false;
            }
        }
        let Some(path) = &self.config_path else {
            return true;
        };
        if !self.config_files.is_empty() {
            // Pointing a link at another file leaves the files read before
            // unchanged, so their text alone cannot show it.
            let links_unchanged = self.config_links.iter().all(|(link, real)| {
                dunce::canonicalize(link).is_ok_and(|now| crate::watch::paths_equal(&now, real))
            });
            return links_unchanged
                && self.config_files.iter().all(|(file, expected)| {
                    std::fs::read_to_string(file).is_ok_and(|actual| &actual == expected)
                });
        }
        match std::fs::read_to_string(path) {
            Ok(source) => self.config_text.as_ref() == Some(&source),
            Err(error) => {
                error.kind() == std::io::ErrorKind::NotFound && self.config_text.is_none()
            }
        }
    }

    pub(crate) fn config_watch_paths(&self) -> Vec<PathBuf> {
        if self.config_watch.is_empty() {
            self.config_path.iter().cloned().collect()
        } else {
            self.config_watch.clone()
        }
    }

    /// Resolve the effective material before configuring the renderer so that
    /// opacity and future toggles reflect the result of the Windows API call.
    pub fn apply_backdrop(
        &mut self,
        previous: Background,
        mut set_acrylic: impl FnMut(bool) -> Result<()>,
    ) -> Result<()> {
        let enable = self.background == Background::Acrylic;
        if enable == (previous == Background::Acrylic) {
            return Ok(());
        }
        if let Err(error) = set_acrylic(enable) {
            if !enable {
                return Err(error);
            }
            // The DWM attribute may have succeeded before frame extension failed.
            let _ = set_acrylic(false);
            self.background = Background::Opaque;
            self.opacity = 1.;
        }
        Ok(())
    }
}

struct ConfigSelection {
    path: Option<PathBuf>,
    default_path: Option<PathBuf>,
    legacy_lua: bool,
}

fn linked_config_files(watch: &[PathBuf], files: &[(PathBuf, String)]) -> Vec<(PathBuf, PathBuf)> {
    use crate::watch::{normalize_path, paths_equal};
    watch
        .iter()
        .filter_map(|watched| {
            let real = dunce::canonicalize(watched).ok()?;
            let written = std::path::absolute(watched).ok()?;
            let read = files.iter().any(|(file, _)| paths_equal(file, &real));
            (read && !paths_equal(&normalize_path(&written), &real))
                .then(|| (watched.clone(), real))
        })
        .collect()
}

fn select_config(
    config_file: Option<PathBuf>,
    no_config: bool,
    config_path: Option<PathBuf>,
    watch_paths: &mut Vec<PathBuf>,
) -> ConfigSelection {
    if no_config {
        return ConfigSelection {
            path: None,
            default_path: None,
            legacy_lua: false,
        };
    }
    if let Some(path) = config_file {
        push_unique_watch(
            watch_paths,
            std::path::absolute(&path).unwrap_or_else(|_| path.clone()),
        );
        return ConfigSelection {
            path: Some(path),
            default_path: None,
            legacy_lua: false,
        };
    }
    let Some(path) = config_path else {
        return ConfigSelection {
            path: None,
            default_path: None,
            legacy_lua: false,
        };
    };
    let is_tsx = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tsx"));
    let ts = if is_tsx {
        path.with_extension("ts")
    } else {
        path.clone()
    };
    let tsx = if is_tsx {
        path
    } else {
        path.with_extension("tsx")
    };
    push_unique_watch(watch_paths, ts.clone());
    push_unique_watch(watch_paths, tsx.clone());
    let selected = if ts.is_file() {
        ts.clone()
    } else if tsx.is_file() {
        tsx
    } else {
        ts.clone()
    };
    let legacy_lua = !selected.exists() && selected.with_extension("lua").is_file();
    ConfigSelection {
        path: Some(selected),
        default_path: Some(ts),
        legacy_lua,
    }
}

struct LoadedConfig {
    config: config::Config,
    text: Option<String>,
    files: Vec<(PathBuf, String)>,
}

fn load_config(
    config_path: Option<&Path>,
    explicit: bool,
    preloaded_text: Option<Option<String>>,
    watch_paths: &mut Vec<PathBuf>,
) -> Result<LoadedConfig> {
    let config_text = match preloaded_text {
        Some(text) => text,
        None => match config_path {
            Some(path) => read_config_file(path, explicit)?,
            None => None,
        },
    };
    let (config, files) = match (config_path, &config_text) {
        (Some(path), Some(text)) => {
            let evaluation = config::evaluate_with_files(path, text);
            let eval_watch = evaluation.watch_paths;
            if explicit {
                watch_paths.clear();
            }
            for path in eval_watch {
                push_unique_watch(watch_paths, path);
            }
            evaluation
                .result
                .with_context(|| format!("load {}", path.display()))?
        }
        _ => (config::Config::default(), Vec::new()),
    };
    Ok(LoadedConfig {
        config,
        text: config_text,
        files,
    })
}

fn read_config_file(path: &Path, explicit: bool) -> Result<Option<String>> {
    match std::fs::metadata(path) {
        Ok(metadata) => ensure!(
            metadata.len() <= config::MAX_CONFIG_BYTES as u64,
            "configuration file exceeds 1 MiB: {}",
            path.display()
        ),
        Err(error) if !explicit && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    }
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn push_unique_watch(paths: &mut Vec<PathBuf>, path: PathBuf) {
    let path = crate::watch::normalize_path(&path);
    if !paths.contains(&path) {
        paths.push(path);
    }
}

fn default_command(command: Vec<String>, nu_available: impl FnOnce() -> bool) -> Vec<String> {
    if command
        .first()
        .is_some_and(|name| name.eq_ignore_ascii_case("nu") || name.eq_ignore_ascii_case("nu.exe"))
        && !nu_available()
    {
        vec![std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())]
    } else {
        command
    }
}

fn nu_available() -> bool {
    use windows_sys::Win32::Storage::FileSystem::SearchPathW;
    let name: Vec<_> = "nu.exe\0".encode_utf16().collect();
    // SAFETY: `name` is null-terminated UTF-16 and null output buffer queries existence/length.
    unsafe {
        SearchPathW(
            std::ptr::null(),
            name.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) != 0
    }
}

/// The Windows app color mode: light when "Choose your app mode" is Light.
#[cfg(feature = "client")]
pub(crate) fn system_appearance() -> config::Appearance {
    let light = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_u32("AppsUseLightTheme"))
        .is_ok_and(|value| value != 0);
    if light {
        config::Appearance::Light
    } else {
        config::Appearance::Dark
    }
}

#[cfg(not(feature = "client"))]
pub(crate) fn system_appearance() -> config::Appearance {
    config::Appearance::Dark
}
