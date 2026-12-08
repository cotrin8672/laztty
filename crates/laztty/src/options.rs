use crate::config::{self, KeyMap, Palette};
use anyhow::Context;
use anyhow::{Result, ensure};
use clap::{
    CommandFactory, FromArgMatches, Parser, ValueEnum, error::ErrorKind, parser::ValueSource,
};
use std::path::PathBuf;

const AFTER_HELP: &str = "\
Run laztty test [all|webview|kgp] to try the graphics features.
Use laztty session --help to create or reconnect to a server-owned terminal.
Use laztty test --help for more options.

Without a configured opacity, opaque uses 1, transparent 0.85 and acrylic 0.55.
Use Ctrl+Shift+left drag to move the window, Alt+left drag for block selection, and Alt+F4 to close.
Without a user file, the bundled profile opens Nu maximized with Acrylic and
UDEV Gothic at 11 pt. If Windows cannot enable the bundled Acrylic background,
the terminal opens opaque. Missing Nu falls back to COMSPEC. --no-config opens
the generic 12 pt opaque COMSPEC profile.";

pub fn help() -> String {
    Cli::command().render_help().to_string()
}

#[derive(Parser)]
#[command(name = "laztty", args_override_self = true, after_help = AFTER_HELP)]
struct Cli {
    /// Override the configured background
    #[arg(long, value_enum)]
    background: Option<Background>,
    /// Default background opacity, 0 through 1
    #[arg(long, value_parser = parse_opacity, value_name = "NUMBER", allow_negative_numbers = true)]
    opacity: Option<f32>,
    /// Font family
    #[arg(long, value_parser = parse_font, value_name = "FAMILY")]
    font: Option<String>,
    /// Positive size up to 256 pt
    #[arg(long, value_parser = parse_font_size, value_name = "POINTS", allow_negative_numbers = true)]
    font_size: Option<f32>,
    /// Window frame (default: resize)
    #[arg(long, value_enum)]
    decorations: Option<Decorations>,
    /// Load an explicit TypeScript configuration
    #[arg(long, value_parser = parse_path, value_name = "PATH", overrides_with = "no_config")]
    config_file: Option<PathBuf>,
    /// Start the child program in this directory
    #[arg(long, value_parser = parse_cwd, value_name = "DIRECTORY")]
    cwd: Option<PathBuf>,
    /// Use built-in settings and CLI options
    #[arg(long, overrides_with = "config_file")]
    no_config: bool,
    /// Child program followed by its arguments
    #[arg(trailing_var_arg = true, num_args = 0.., value_name = "PROGRAM")]
    command: Vec<String>,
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
    pub report_unmodified_auxiliary_buttons: bool,
    pub palette: Palette,
    pub config_path: Option<PathBuf>,
    pub config_text: Option<String>,
    pub pane_formatter: Option<config::PaneTitleFormatter>,
    pub config_modules: Vec<config::ConfigModule>,
    pub start_maximized: bool,
    pub show_status_line: bool,
    pub status_line: crate::status_line::StatusLineOptions,
    pub webview: Option<config::GridWebViewConfig>,
    pub initial_grid: (u16, u16),
    pub cursor_style: config::CursorStyle,
    pub blink_rate: u32,
}

impl Options {
    /// Returns None when the caller should print command-line help.
    pub fn parse(args: impl Iterator<Item = String>) -> Result<Option<Self>> {
        Self::load(args, true)
    }
    pub fn load(args: impl Iterator<Item = String>, startup: bool) -> Result<Option<Self>> {
        Self::load_with_default_path(args, startup, config::default_path())
    }
    fn load_with_default_path(
        args: impl Iterator<Item = String>,
        startup: bool,
        mut config_path: Option<PathBuf>,
    ) -> Result<Option<Self>> {
        let mut parser = Cli::command();
        let matches =
            match parser.try_get_matches_from_mut(std::iter::once("laztty".into()).chain(args)) {
                Ok(matches) => matches,
                Err(error) if error.kind() == ErrorKind::DisplayHelp => return Ok(None),
                Err(error) => return Err(error.into()),
            };
        // Inherit the effective explicit options from clap's declarations. CWD
        // is supplied from the active session when a new window is spawned.
        let mut window_args = Vec::new();
        for arg in parser
            .get_arguments()
            .filter(|arg| arg.get_long().is_some() && arg.get_id() != "cwd")
        {
            if matches.value_source(arg.get_id().as_str()) != Some(ValueSource::CommandLine) {
                continue;
            }
            if arg.get_action().takes_values() {
                window_args.extend(
                    matches
                        .get_raw(arg.get_id().as_str())
                        .unwrap()
                        .map(|value| {
                            format!("--{}={}", arg.get_long().unwrap(), value.to_string_lossy())
                        }),
                );
            } else {
                window_args.push(format!("--{}", arg.get_long().unwrap()));
            }
        }
        let Cli {
            background,
            opacity,
            font,
            font_size,
            decorations,
            config_file,
            cwd,
            no_config,
            mut command,
        } = Cli::from_arg_matches(&matches)?;
        let cwd = cwd.unwrap_or(std::env::current_dir()?);
        let resize_only = decorations.map(|v| matches!(v, Decorations::Resize));
        let explicit = config_file.is_some();
        let use_bundled = !no_config && !explicit;
        if no_config {
            config_path = None;
        } else if let Some(path) = config_file {
            config_path = Some(path);
        }
        let config_text = match &config_path {
            Some(path) => match std::fs::read_to_string(path) {
                Ok(text) => Some(text),
                Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
            },
            None => None,
        };
        let bundled = use_bundled && config_text.is_none();
        let (cfg, config_modules) = match (&config_path, &config_text) {
            (Some(path), Some(text)) => config::evaluate(path, text, startup)
                .with_context(|| format!("load {}", path.display()))?,
            _ if bundled => config::evaluate(
                std::path::Path::new("bundled/laztty.ts"),
                include_str!("../../../examples/laztty.ts"),
                startup,
            )?,
            _ => (config::Config::default(), Vec::new()),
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
        if command.is_empty() {
            command.clone_from(&default_command);
        }
        let location = || {
            format!(
                "load {}",
                config_path
                    .as_deref()
                    .unwrap_or(std::path::Path::new("laztty.ts"))
                    .display()
            )
        };
        Ok(Some(Self {
            background,
            bundled_backdrop,
            opacity,
            backdrop_toggle_opacity: cfg.backdrop_toggle_opacity.unwrap_or(0.7),
            command,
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
            report_unmodified_auxiliary_buttons: cfg
                .report_unmodified_auxiliary_buttons
                .unwrap_or(true),
            palette: cfg.colors.palette().with_context(location)?,
            config_path,
            config_text,
            pane_formatter: cfg.pane_formatter,
            config_modules,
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
        }))
    }

    pub fn config_is_unchanged(&self) -> bool {
        let Some(path) = &self.config_path else {
            return true;
        };
        let main_unchanged = match std::fs::read_to_string(path) {
            Ok(source) => self.config_text.as_ref() == Some(&source),
            Err(error) => {
                error.kind() == std::io::ErrorKind::NotFound && self.config_text.is_none()
            }
        };
        main_unchanged
            && self.config_modules.iter().all(|module| {
                std::fs::read_to_string(&module.path).is_ok_and(|source| source == module.source)
            })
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

fn nu_available() -> bool {
    use windows_sys::Win32::Storage::FileSystem::SearchPathW;
    let name: Vec<_> = "nu.exe\0".encode_utf16().collect();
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

    fn parse(args: &[&str]) -> Result<Options> {
        Options::parse(
            std::iter::once("--no-config".to_owned()).chain(args.iter().map(|s| (*s).to_owned())),
        )?
        .ok_or_else(|| anyhow::anyhow!("help requested"))
    }

    #[test]
    fn webview_resolves_an_unbuilt_html_path_relative_to_the_profile() {
        assert!(parse(&[]).unwrap().webview.is_none());
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("laztty.ts");
        std::fs::write(
            &profile,
            "import { laztty } from 'laztty'; \
             laztty.opt.webview = { html: './ui/dist/INDEX.HTML', column: 4, columns: 32, rows: 8 };",
        )
        .unwrap();

        let config = parse(&["--config-file", profile.to_str().unwrap()])
            .unwrap()
            .webview
            .unwrap();
        let html = std::path::absolute(dir.path().join("ui/dist/INDEX.HTML")).unwrap();
        assert_eq!(config.html, html);
        assert!(!config.html.exists());
        assert_eq!((config.column, config.row), (4, 0));
        assert_eq!((config.columns.get(), config.rows.get()), (32, 8));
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
    fn example_loads_and_cli_overrides_each_setting() {
        let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/laztty.ts");
        let cfg = parse(&["--config-file", example]).unwrap();
        assert!(cfg.resize_only);
        assert_eq!(cfg.font.as_deref(), Some("UDEV Gothic 35NFLG"));
        assert_eq!(cfg.font_size, 11.);
        assert_eq!(cfg.background, Background::Acrylic);
        assert_eq!(cfg.opacity, 0.);
        assert_eq!(cfg.command, ["nu"]);
        assert!(matches!(cfg.color_output, laztty_core::ColorOutput::Always));
        let cfg = parse(&[
            "--config-file",
            example,
            "--font-size",
            "14",
            "--decorations",
            "full",
            "--background",
            "opaque",
            "--",
            "cmd",
            "/d",
        ])
        .unwrap();
        assert!(!cfg.resize_only);
        assert_eq!(cfg.font_size, 14.);
        assert_eq!(cfg.opacity, 1.);
        assert_eq!(cfg.command, ["cmd", "/d"]);
        assert_eq!(cfg.default_command, ["nu"]);
        assert!(parse(&[]).unwrap().resize_only);
    }

    #[test]
    fn absent_user_file_loads_the_bundled_profile_and_no_config_bypasses_it() {
        let absent = std::path::absolute(format!(
            "target/missing-profile-{}/laztty.ts",
            std::process::id()
        ))
        .unwrap();
        assert!(!absent.exists());
        let load = |args: &[&str]| {
            Options::load_with_default_path(
                args.iter().map(|s| s.to_string()),
                true,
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
        let ctrl = laztty_core::KeyModifiers {
            ctrl: true,
            ..Default::default()
        };
        assert!(matches!(
            normal.keys.lookup(u16::from(b'C'), ctrl),
            Some(config::Action::CopyOrInterrupt)
        ));
        let ctrl_shift = laztty_core::KeyModifiers {
            shift: true,
            ..ctrl
        };
        assert!(matches!(
            normal.keys.lookup(u16::from(b'C'), ctrl_shift),
            Some(config::Action::CopyTo)
        ));
        assert!(matches!(
            normal.keys.lookup(u16::from(b'V'), ctrl),
            Some(config::Action::PasteFrom)
        ));
        assert!(matches!(
            normal.keys.lookup(u16::from(b'V'), ctrl_shift),
            Some(config::Action::PasteFrom)
        ));
        for &key in b"CV" {
            assert!(normal.keys.lookup(key.into(), Default::default()).is_none());
            assert!(
                normal
                    .keys
                    .lookup(key.into(), laztty_core::KeyModifiers { alt: true, ..ctrl })
                    .is_none()
            );
        }
        assert!(matches!(
            normal.keys.lookup(
                windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ADD,
                ctrl
            ),
            Some(config::Action::IncreaseFontSize)
        ));
        assert!(matches!(
            normal.keys.lookup(
                windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_OEM_PLUS,
                ctrl
            ),
            Some(config::Action::IncreaseFontSize)
        ));
        let generic = load(&["--no-config"]);
        assert!(!generic.start_maximized);
        assert_eq!(generic.initial_grid, (100, 30));
        assert!(generic.font.is_none());
        assert!(generic.keys.lookup(u16::from(b'C'), ctrl).is_none());
    }

    #[test]
    fn unavailable_bundled_acrylic_resolves_opaque_on_start_and_reload() {
        for startup in [true, false] {
            let mut options = Options::load_with_default_path(std::iter::empty(), startup, None)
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
        }
        let mut supported = Options::load_with_default_path(std::iter::empty(), true, None)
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
        let example = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/laztty.ts"
        ));
        for (args, file) in [
            (vec!["--background", "acrylic"], None),
            (vec![], Some(example.clone())),
            (vec!["--config-file", example.to_str().unwrap()], None),
        ] {
            let mut options =
                Options::load_with_default_path(args.into_iter().map(str::to_owned), true, file)
                    .unwrap()
                    .unwrap();
            let err = options
                .apply_backdrop(Background::Opaque, |_| {
                    anyhow::bail!("unsupported DWM attribute")
                })
                .unwrap_err();
            assert_eq!(err.to_string(), "unsupported DWM attribute");
            assert_eq!(options.background, Background::Acrylic);
        }
    }

    #[test]
    fn detects_import_changes_and_validates_configurable_ui_options() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("laztty.ts");
        let settings = temp.path().join("settings.ts");
        std::fs::write(&profile, "import './settings.ts';").unwrap();
        let source = r##"import { laztty } from 'laztty';
            laztty.opt.font_zoom_factor = 1.25;
            laztty.opt.backdrop_toggle_opacity = 0.5;
            laztty.opt.status_line = { tab_max_width: 32, directory_max_width: 14, accent: '#123456' };
        "##;
        std::fs::write(&settings, source).unwrap();
        let load = || parse(&["--config-file", profile.to_str().unwrap()]);
        let initial = load().unwrap();
        assert!(initial.config_is_unchanged());
        assert_eq!(initial.font_zoom_factor, 1.25);
        assert_eq!(initial.backdrop_toggle_opacity, 0.5);
        assert_eq!(initial.status_line.tab_max_width.get(), 32);
        assert_eq!(initial.status_line.directory_max_width.get(), 14);
        assert_eq!(initial.status_line.accent.r, 0x12);

        std::fs::write(&settings, source.replace("1.25", "1.5")).unwrap();
        assert!(!initial.config_is_unchanged());
        assert_eq!(load().unwrap().font_zoom_factor, 1.5);
        for invalid in [
            source.replace("1.25", "1"),
            source.replace("0.5", "1.5"),
            source.replace("0.5", "Infinity"),
            source.replace("32", "0"),
        ] {
            std::fs::write(&settings, invalid).unwrap();
            assert!(load().is_err());
        }
    }
}
