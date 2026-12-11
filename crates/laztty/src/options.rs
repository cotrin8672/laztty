use crate::config::{self, KeyMap, Palette};
use crate::session_wire::LaunchStyle;
use anyhow::Context;
use anyhow::{Result, ensure};
use clap::{
    ArgMatches, Args, Command, CommandFactory, FromArgMatches, Parser, ValueEnum, error::ErrorKind,
    parser::ValueSource,
};
use laztty_session::SshHost;
use std::path::{Path, PathBuf};

const AFTER_HELP: &str = "\
Run laztty test [all|webview|kgp] to try the graphics features.
Use laztty session --help to create or reconnect to a server-owned terminal.
Use laztty test --help for more options.

Without a configured opacity, opaque uses 1, transparent 0.85 and acrylic 0.55.
Keyboard shortcuts are unbound until assigned in laztty.lua.
Use Ctrl+Shift+left drag to move the window and Alt+left drag for block selection.
Without a user file, the bundled profile opens Nu maximized with Acrylic and
UDEV Gothic at 11 pt. If Windows cannot enable the bundled Acrylic background,
the terminal opens opaque. Missing Nu falls back to COMSPEC. --no-config opens
the generic 12 pt opaque COMSPEC profile.";

pub fn help() -> String {
    Cli::command().render_help().to_string()
}

#[derive(Clone, Default, Args)]
pub(crate) struct WindowArgs {
    /// Override the configured background
    #[arg(long, value_enum, overrides_with = "background")]
    background: Option<Background>,
    /// Default background opacity, 0 through 1
    #[arg(
        long,
        value_parser = parse_opacity,
        value_name = "NUMBER",
        allow_negative_numbers = true,
        overrides_with = "opacity"
    )]
    opacity: Option<f32>,
    /// Font family
    #[arg(long, value_parser = parse_font, value_name = "FAMILY", overrides_with = "font")]
    font: Option<String>,
    /// Positive size up to 256 pt
    #[arg(
        long,
        value_parser = parse_font_size,
        value_name = "POINTS",
        allow_negative_numbers = true,
        overrides_with = "font_size"
    )]
    font_size: Option<f32>,
    /// Window frame (default: resize)
    #[arg(long, value_enum, overrides_with = "decorations")]
    decorations: Option<Decorations>,
    /// Load an explicit Lua configuration
    #[arg(
        long,
        value_parser = parse_path,
        value_name = "PATH",
        overrides_with_all = ["config_file", "no_config"]
    )]
    config_file: Option<PathBuf>,
    /// Use built-in settings and CLI options
    #[arg(long, overrides_with_all = ["no_config", "config_file"])]
    no_config: bool,
}

#[derive(Clone, Default, Args)]
pub(crate) struct ChildArgs {
    /// Start the child program in this directory
    #[arg(long, value_parser = parse_cwd, value_name = "DIRECTORY", overrides_with = "cwd")]
    cwd: Option<PathBuf>,
    /// Open an SSH pane using this OpenSSH host alias
    #[arg(long = "ssh", value_name = "ALIAS", overrides_with = "ssh_host")]
    ssh_host: Option<SshHost>,
}

#[derive(Parser)]
#[command(name = "laztty", after_help = AFTER_HELP)]
struct Cli {
    #[command(flatten)]
    window: WindowArgs,
    #[command(flatten)]
    child: ChildArgs,
    /// Child program followed by its arguments
    #[arg(
        trailing_var_arg = true,
        num_args = 0..,
        value_name = "PROGRAM",
        conflicts_with = "ssh_host"
    )]
    command: Vec<String>,
}

pub(crate) fn extract_window_args(matches: &ArgMatches) -> Vec<String> {
    let window_cmd = WindowArgs::augment_args(Command::new("window"));
    let mut window_args = Vec::new();
    for arg in window_cmd
        .get_arguments()
        .filter(|arg| arg.get_long().is_some())
    {
        let id = arg.get_id().as_str();
        if matches.value_source(id) != Some(ValueSource::CommandLine) {
            continue;
        }
        let long = arg.get_long().unwrap();
        if !arg.get_action().takes_values() {
            window_args.push(format!("--{long}"));
        } else if let Some(raw) = matches.get_raw(id) {
            window_args.extend(raw.map(|value| format!("--{long}={}", value.to_string_lossy())));
        }
    }
    window_args
}

#[derive(Clone, Default)]
struct ParsedArgs {
    window: WindowArgs,
    child: ChildArgs,
    command: Vec<String>,
    window_args: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Decorations {
    Full,
    Resize,
}

fn parse_opacity(value: &str) -> std::result::Result<f32, String> {
    value
        .parse::<f32>()
        .ok()
        .filter(|v| (0.0..=1.0).contains(v))
        .ok_or_else(|| "expected a number between 0 and 1".into())
}

fn parse_font_size(value: &str) -> std::result::Result<f32, String> {
    value
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= 256.0)
        .ok_or_else(|| "expected a positive number up to 256 points".into())
}

fn parse_font(value: &str) -> std::result::Result<String, String> {
    (!value.trim().is_empty())
        .then(|| value.to_owned())
        .ok_or_else(|| "expected a font family name".into())
}

fn parse_path(value: &str) -> std::result::Result<PathBuf, String> {
    if value.is_empty() {
        return Err("expected a nonempty path".into());
    }
    std::path::absolute(value).map_err(|e| e.to_string())
}

fn parse_cwd(value: &str) -> std::result::Result<PathBuf, String> {
    let path = parse_path(value)?;
    path.is_dir()
        .then_some(path)
        .ok_or_else(|| format!("directory not found: {value}"))
}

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
    pub cwd: PathBuf,
    pub window_args: Vec<String>,
    pub launch_menu: Vec<config::LaunchCommand>,
    pub color_output: laztty_core::ColorOutput,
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
    #[allow(dead_code)]
    pub show_status_line: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub webview: Option<config::GridWebViewConfig>,
    pub initial_grid: (u16, u16),
    pub cursor_style: config::CursorStyle,
    pub blink_rate: u32,
    pub kitty_graphics: laztty_core::KittyGraphicsOptions,
    pub(crate) shell_handlers: config::ShellHandlers,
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
        let resize_only = decorations.map(|v| matches!(v, Decorations::Resize));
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
            Background::Acrylic => 0.55,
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
            cwd,
            window_args,
            launch_menu: cfg.launch_menu,
            color_output: cfg.color_output.unwrap_or(laztty_core::ColorOutput::Auto),
            font: font.or(cfg.font),
            font_size: font_size.or(cfg.font_size).unwrap_or(12.),
            font_zoom_factor: cfg.font_zoom_factor.unwrap_or(1.1),
            synthetic_bold: cfg.synthetic_bold,
            resize_only: resize_only.unwrap_or(!matches!(
                cfg.window_decorations,
                Some(config::Decorations::Full)
            )),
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
            show_status_line: cfg.show_status_line,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_profile_is_explicit_and_is_not_inherited_by_new_windows() {
        let profile = parse(&["--no-config", "--ssh", "lab-1.example"]).unwrap();
        assert_eq!(profile.command, ["ssh.exe", "lab-1.example"]);
        assert_eq!(
            profile.ssh_host.as_ref().map(SshHost::as_str),
            Some("lab-1.example"),
        );
        assert_eq!(profile.window_args, ["--no-config"]);
        let local = parse(&["--no-config"]).unwrap();
        assert_eq!(profile.default_command, local.command);
        for args in [
            &["ssh", "lab-1.example", "-v"][..],
            &["--", "ssh", "lab-1.example", "-v"],
        ] {
            let command = parse(args).unwrap();
            assert_eq!(command.command, ["ssh", "lab-1.example", "-v"]);
            assert_eq!(command.ssh_host, None);
        }
        for args in [
            &["--ssh"][..],
            &["--ssh="],
            &["--ssh=-o"],
            &["--ssh", "host with spaces"],
            &["--ssh", "user@host"],
            &["--ssh", "lab-1.example", "--", "pwsh"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn effective_options_round_trip_without_inheriting_cwd_or_child_arguments() {
        let cwd = std::env::current_dir().unwrap();
        let cwd = cwd.to_str().unwrap();
        let first = parse(&[
            "--font-size",
            "10",
            "--font-size=14",
            "--cwd",
            cwd,
            "--background=transparent",
            "--opacity",
            ".4",
            "--font",
            "日本語 font",
            "nu",
            "--help",
            "--font-size",
            "200",
        ])
        .unwrap();
        assert_eq!(first.command, ["nu", "--help", "--font-size", "200"]);
        assert!(
            !first
                .window_args
                .iter()
                .any(|arg| arg == "--cwd" || arg == "nu")
        );
        let mut inherited = first.window_args.clone();
        inherited.extend([
            "--cwd".into(),
            cwd.into(),
            "--".into(),
            "cmd.exe".into(),
            "/d".into(),
        ]);
        let next = Options::parse(inherited.into_iter()).unwrap().unwrap();
        assert_eq!(next.background, first.background);
        assert_eq!(next.opacity, first.opacity);
        assert_eq!(next.font, first.font);
        assert_eq!(next.font_size, 14.);
        assert_eq!(next.cwd, first.cwd);
        assert_eq!(next.command, ["cmd.exe", "/d"]);
        assert!(next.config_path.is_none());
    }

    #[test]
    fn last_config_choice_wins_and_unknown_options_are_rejected() {
        let missing = "laztty-nonexistent-config-test.ts";
        assert!(
            parse(&["--config-file", missing, "--no-config"])
                .unwrap()
                .config_path
                .is_none()
        );
        assert!(parse(&["--config-file", missing]).is_err());
        assert!(parse(&["--unknown"]).is_err());
        assert_eq!(
            parse(&["--", "--unknown", "--help"]).unwrap().command,
            ["--unknown", "--help"]
        );
        assert!(parse(&["--font", "   "]).is_err());
        assert!(parse(&["--font-size", "inf"]).is_err());
        assert!(parse(&["--cwd", ""]).is_err());
        assert!(parse(&["--config-file", ""]).is_err());
        let first = parse(&["--font=--help"]).unwrap();
        let inherited = Options::parse(first.window_args.into_iter())
            .unwrap()
            .unwrap();
        assert_eq!(inherited.font.as_deref(), Some("--help"));
        let help = help();
        for flag in [
            "--cwd",
            "--config-file",
            "--background",
            "--help",
            "PROGRAM",
        ] {
            assert!(help.contains(flag), "{help}");
        }
    }

    #[test]
    fn parses_kitty_graphics_opt_in_and_checks_the_storage_budget() {
        let file = tempfile::Builder::new().suffix(".lua").tempfile().unwrap();
        let path = file.path().to_str().unwrap();
        assert_eq!(parse(&[]).unwrap().kitty_graphics, Default::default());
        std::fs::write(
            path,
            "return {kitty_graphics = {allow_local_media = true, image_storage_mib = 128}}",
        )
        .unwrap();
        let options = parse(&["--config-file", path]).unwrap().kitty_graphics;
        assert_eq!(options.image_storage_mib, 128);
        assert!(options.for_local_pty(true).allow_local_media);
        assert!(!options.for_local_pty(false).allow_local_media);
        std::fs::write(path, "return {kitty_graphics = {image_storage_mib = 257}}").unwrap();
        let error = parse(&["--config-file", path]).err().unwrap();
        assert!(format!("{error:#}").contains("kitty_graphics.image_storage_mib"));
    }

    fn parse(args: &[&str]) -> Result<Options> {
        Options::parse(
            std::iter::once("--no-config".to_owned()).chain(args.iter().map(|s| (*s).to_owned())),
        )?
        .ok_or_else(|| anyhow::anyhow!("help requested"))
    }

    #[test]
    fn opacity_and_argv_are_independent() {
        let options = parse(&["--opacity", ".4", "--", "nu", "--background", "other"]).unwrap();
        assert_eq!(options.background, Background::Transparent);
        assert_eq!(options.opacity, 0.4);
        assert_eq!(options.command, ["nu", "--background", "other"]);
        assert_eq!(
            parse(&["nu", "--opacity", "2"]).unwrap().command,
            ["nu", "--opacity", "2"]
        );
    }

    #[test]
    fn validates_backdrop_settings() {
        assert!(parse(&["--opacity", "NaN"]).is_err());
        assert!(parse(&["--opacity", "2"]).is_err());
        assert!(parse(&["--background", "opaque", "--opacity", ".8"]).is_err());
        assert!(parse(&["--background"]).is_err());
        assert_eq!(
            parse(&["--background", "acrylic"]).unwrap().opacity,
            0.55_f32
        );
    }

    #[test]
    fn separates_help_and_window_options_from_child_arguments() {
        assert!(
            Options::parse(["--help".into()].into_iter())
                .unwrap()
                .is_none()
        );
        let opts = parse(&[
            "--decorations",
            "resize",
            "--font",
            "UDEV Gothic 35NFLG",
            "--font-size",
            "11",
            "--",
            "nu",
            "--help",
        ])
        .unwrap();
        assert!(opts.resize_only);
        assert_eq!(opts.font.as_deref(), Some("UDEV Gothic 35NFLG"));
        assert_eq!(opts.font_size, 11.0);
        assert_eq!(opts.command, ["nu", "--help"]);
        assert!(parse(&["--font-size", "NaN"]).is_err());
        assert!(parse(&["--font-size", "0"]).is_err());
        assert!(parse(&["--decorations", "other"]).is_err());
    }

    #[test]
    fn absent_user_file_loads_the_bundled_profile_and_no_config_bypasses_it() {
        let absent = std::path::absolute(format!(
            "target/missing-profile-{}/laztty.lua",
            std::process::id()
        ))
        .unwrap();
        assert!(!absent.exists());
        let load = |args: &[&str]| {
            Options::load_with_default_path(
                args.iter().map(|s| s.to_string()),
                Some(absent.clone()),
            )
            .unwrap()
            .unwrap()
        };
        let normal = load(&[]);
        assert!(normal.start_maximized);
        assert_eq!(normal.initial_grid, (80, 25));
        assert_eq!(normal.blink_rate, 500);
        assert_eq!(normal.font.as_deref(), Some("UDEV Gothic 35NFLG"));
        let generic = load(&["--no-config"]);
        assert!(!generic.start_maximized);
        assert_eq!(generic.initial_grid, (100, 30));
        assert!(generic.font.is_none());
        assert!(
            generic
                .keys
                .lookup(u16::from(b'C'), Default::default())
                .is_none()
        );
    }

    #[test]
    fn unavailable_bundled_acrylic_resolves_opaque_on_start_and_reload() {
        let mut options = Options::load_with_default_path(std::iter::empty(), None)
            .unwrap()
            .unwrap();
        let mut calls = Vec::new();
        options
            .apply_backdrop(Background::Opaque, |on| {
                calls.push(on);
                anyhow::bail!("unsupported DWM attribute")
            })
            .unwrap();
        assert_eq!(calls, [true, false]);
        assert_eq!(
            (options.background, options.opacity),
            (Background::Opaque, 1.)
        );
        options
            .apply_backdrop(Background::Opaque, |_| panic!("unchanged material"))
            .unwrap();
        let mut supported = Options::load_with_default_path(std::iter::empty(), None)
            .unwrap()
            .unwrap();
        supported
            .apply_backdrop(Background::Opaque, |on| {
                assert!(on);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            (supported.background, supported.opacity),
            (Background::Acrylic, 0.)
        );
    }

    #[test]
    fn unavailable_explicit_acrylic_reports_the_dwm_error() {
        let mut options = parse(&["--background", "acrylic"]).unwrap();
        assert!(
            options
                .apply_backdrop(Background::Opaque, |_| anyhow::bail!(
                    "unsupported DWM attribute"
                ))
                .is_err()
        );
    }

    #[test]
    fn only_lua_is_discovered_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("laztty.lua");
        let ts = path.with_extension("ts");
        std::fs::write(&ts, "return { font_size=99 }").unwrap();
        let load = || {
            Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
                .unwrap()
                .unwrap()
        };
        let first = load();
        assert!(first.config_text.is_none());
        assert!(parse(&["--config-file", ts.to_str().unwrap()]).is_err());
        std::fs::write(&path, "return { font_size=19 }").unwrap();
        assert!(!first.config_is_unchanged());
        let options = load();
        assert_eq!(options.font_size, 19.);
        assert!(options.config_is_unchanged());
        assert_eq!(
            parse(&["--config-file", path.to_str().unwrap(), "--font-size", "14"])
                .unwrap()
                .font_size,
            14.
        );
    }

    #[test]
    fn read_config_source_and_reload_with_source_match_disk_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("laztty.lua");
        let missing_default =
            Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
                .unwrap()
                .unwrap();
        assert_eq!(missing_default.read_config_source().unwrap(), None);

        std::fs::write(&path, "return { font_size=21 }").unwrap();
        let source = missing_default.read_config_source().unwrap();
        assert_eq!(source.as_deref(), Some("return { font_size=21 }"));
        let reloaded = missing_default.reload_with_source(source).unwrap();
        assert_eq!(reloaded.font_size, 21.);
        assert!(reloaded.config_is_unchanged());

        let explicit = parse(&["--config-file", path.to_str().unwrap()]).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(explicit.read_config_source().is_err());
    }
}
