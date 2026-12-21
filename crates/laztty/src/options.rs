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
    bundled_backdrop: bool,
    pub opacity: f32,
    pub backdrop_toggle_opacity: f32,
    pub command: Vec<String>,
    pub ssh_host: Option<SshHost>,
    pub default_command: Vec<String>,
    pub program_resume: bool,
    pub resume_rules: Vec<crate::session_wire::ProgramRule>,
    pub cwd: PathBuf,
    pub window_args: Vec<String>,
    pub launch_menu: Vec<config::LaunchCommand>,
    pub color_output: laztty_terminal_api::ColorOutput,
    pub font: Option<String>,
    pub font_size: f32,
    pub font_zoom_factor: f64,
    pub synthetic_bold: bool,
    pub resize_only: bool,
    pub keys: KeyMap,
    pub clipboard_read: config::ClipboardReadPolicy,
    pub report_unmodified_auxiliary_buttons: bool,
    pub palette: Palette,
    pub config_path: Option<PathBuf>,
    pub config_text: Option<String>,
    pub start_maximized: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub webview: Option<config::GridWebViewConfig>,
    pub initial_grid: (u16, u16),
    pub cursor_style: config::CursorStyle,
    pub blink_rate: u32,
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

    pub(crate) fn reload(&self) -> Result<Self> {
        Self::build(
            self.parsed.clone(),
            self.config_path.clone().or_else(config::default_path),
            None,
        )
    }

    pub(crate) fn reload_with_source(&self, config_text: Option<String>) -> Result<Self> {
        Self::build(
            self.parsed.clone(),
            self.config_path.clone().or_else(config::default_path),
            Some(config_text),
        )
    }

    pub(crate) fn read_config_source(&self) -> Result<Option<String>> {
        let Some(path) = &self.config_path else {
            return Ok(None);
        };
        let explicit = self.parsed.window.config_file.is_some();
        read_config_file(path, explicit)
    }

    fn load_with_default_path(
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
        mut config_path: Option<PathBuf>,
        preloaded_text: Option<Option<String>>,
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
        let use_bundled = !no_config && !explicit;
        if no_config {
            config_path = None;
        } else if let Some(path) = config_file {
            config_path = Some(path);
        }
        let config_text = match preloaded_text {
            Some(text) => text,
            None => match &config_path {
                Some(path) => read_config_file(path, explicit)?,
                None => None,
            },
        };
        let bundled = use_bundled && config_text.is_none();
        let cfg = match (&config_path, &config_text) {
            (Some(path), Some(text)) => {
                config::evaluate(path, text).with_context(|| format!("load {}", path.display()))?
            }
            _ if bundled => config::bundled()?,
            _ => config::Config::default(),
        };
        let opacity = opacity.or(if background == Some(Background::Opaque) {
            None
        } else {
            cfg.window_background_opacity
        });
        let bundled_backdrop = bundled && background.is_none();
        let background = background.unwrap_or(
            if matches!(cfg.win32_system_backdrop, Some(config::Backdrop::Acrylic)) {
                Background::Acrylic
            } else if opacity.is_some_and(|v| v < 1.0) {
                Background::Transparent
            } else {
                Background::Opaque
            },
        );
        let opacity = opacity.unwrap_or(match background {
            Background::Opaque => 1.0,
            Background::Transparent => 0.85,
            Background::Acrylic => 0.20,
        });
        ensure!(
            background != Background::Opaque || opacity == 1.0,
            "opaque background requires opacity 1"
        );
        let system_shell = || vec![std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())];
        let mut default_command = cfg.default_prog.unwrap_or_else(system_shell);
        if bundled
            && default_command.first().is_some_and(|program| {
                program.eq_ignore_ascii_case("nu") || program.eq_ignore_ascii_case("nu.exe")
            })
            && !nu_available()
        {
            default_command = system_shell();
        }
        if let Some(host) = &ssh_host {
            command = host.command();
        } else if command.is_empty() {
            command.clone_from(&default_command);
        }
        let location = || {
            format!(
                "load {}",
                config_path
                    .as_deref()
                    .unwrap_or(std::path::Path::new("laztty.lua"))
                    .display()
            )
        };
        cfg.kitty_graphics.validate().with_context(location)?;
        Ok(Self {
            background,
            bundled_backdrop,
            opacity,
            backdrop_toggle_opacity: cfg.backdrop_toggle_opacity.unwrap_or(0.7),
            command,
            ssh_host,
            default_command,
            program_resume: cfg.program_resume.enabled,
            resume_rules: cfg.program_resume.rules,
            cwd,
            window_args,
            launch_menu: cfg.launch_menu,
            color_output: cfg
                .color_output
                .unwrap_or(laztty_terminal_api::ColorOutput::Auto),
            font: font.or(cfg.font),
            font_size: font_size.or(cfg.font_size).unwrap_or(12.),
            font_zoom_factor: cfg.font_zoom_factor.unwrap_or(1.1),
            synthetic_bold: cfg.synthetic_bold,
            resize_only: !matches!(
                decorations.or(cfg.window_decorations),
                Some(config::Decorations::Full)
            ),
            keys: KeyMap::new_with_tables(cfg.keys, cfg.leader, cfg.key_tables)
                .with_context(location)?,
            clipboard_read: cfg.clipboard_read,
            report_unmodified_auxiliary_buttons: cfg
                .report_unmodified_auxiliary_buttons
                .unwrap_or(true),
            palette: cfg.colors.palette().with_context(location)?,
            config_path,
            config_text,
            start_maximized: cfg.start_maximized,
            status_line: cfg.status_line,
            webview: cfg.webview,
            initial_grid: (
                cfg.initial_cols.unwrap_or(100),
                cfg.initial_rows.unwrap_or(30),
            ),
            cursor_style: cfg.default_cursor_style,
            blink_rate: cfg.cursor_blink_rate.unwrap_or(500),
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
            cursor,
            cursor_blinking,
            cursor_foreground: palette.cursor_fg,
            cursor_background: palette.cursor_bg,
            cursor_border: palette.cursor_border,
        }
    }

    pub fn config_is_unchanged(&self) -> bool {
        let Some(path) = &self.config_path else {
            return true;
        };
        match std::fs::read_to_string(path) {
            Ok(source) => self.config_text.as_ref() == Some(&source),
            Err(error) => {
                error.kind() == std::io::ErrorKind::NotFound && self.config_text.is_none()
            }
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
            if enable {
                // The DWM attribute may have succeeded before frame extension failed.
                let _ = set_acrylic(false);
            }
            if !enable || !self.bundled_backdrop {
                return Err(error);
            }
            self.background = Background::Opaque;
            self.opacity = 1.;
        }
        Ok(())
    }
}

fn read_config_file(path: &Path, explicit: bool) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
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
