use crate::config::{self, KeyMap, Palette};
use anyhow::Context;
use anyhow::{Result, bail, ensure};
use std::path::PathBuf;

pub const HELP: &str = "\
Usage: laztty [OPTIONS] [--] [PROGRAM [ARGS...]]

  --background opaque|transparent|acrylic   Override the configured background
  --opacity NUMBER                         Default background opacity, 0 through 1
  --font FAMILY                            DirectWrite font family
  --font-size POINTS                       Positive size up to 256 pt
  --decorations full|resize                Window frame (default: resize)
  --config-file PATH                       Load an explicit Lua configuration
  --cwd DIRECTORY                          Start the child program in this directory
  --no-config                              Use built-in settings and CLI options
  -h, --help                               Print this help

Without a configured opacity, opaque uses 1, transparent 0.85 and acrylic 0.55.
Use Ctrl+Shift+left drag to move the window, Alt+left drag for block selection, and Alt+F4 to close.
Without a user file, the bundled profile opens Nu maximized with Acrylic and
UDEV Gothic at 11 pt. If Windows cannot enable the bundled Acrylic background,
the terminal opens opaque. Missing Nu falls back to COMSPEC. --no-config opens
the generic 12 pt opaque COMSPEC profile.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Opaque,
    Transparent,
    Acrylic,
}

pub struct Options {
    pub background: Background,
    bundled_backdrop: bool,
    pub opacity: f32,
    pub command: Vec<String>,
    pub cwd: PathBuf,
    pub window_args: Vec<String>,
    pub launch_menu: Vec<config::LaunchCommand>,
    pub color_output: laztty_core::ColorOutput,
    pub font: Option<String>,
    pub font_size: f32,
    pub synthetic_bold: bool,
    pub resize_only: bool,
    pub keys: KeyMap,
    pub report_unmodified_auxiliary_buttons: bool,
    pub palette: Palette,
    pub config_path: Option<PathBuf>,
    pub config_text: Option<String>,
    pub start_maximized: bool,
    pub show_status_line: bool,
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
        let raw: Vec<String> = args.collect();
        let mut args = raw.iter().cloned().peekable();
        let mut window_args = Vec::new();
        let mut cwd = std::env::current_dir()?;
        let mut background = None;
        let mut opacity = None;
        let mut font = None;
        let mut font_size = None;
        let mut resize_only = None;
        let mut explicit = false;
        let mut use_bundled = true;
        while let Some(arg) = args.peek().cloned() {
            let start = raw.len() - args.len();
            match arg.as_str() {
                "--cwd" => {
                    args.next();
                    let dir = args
                        .next()
                        .filter(|s| !s.is_empty())
                        .context("--cwd expects a directory")?;
                    cwd = std::path::absolute(dir)?;
                    ensure!(cwd.is_dir(), "directory not found: {}", cwd.display());
                }
                "--help" | "-h" => return Ok(None),
                "--no-config" => {
                    args.next();
                    config_path = None;
                    explicit = false;
                    use_bundled = false;
                }
                "--config-file" => {
                    args.next();
                    let path = args
                        .next()
                        .filter(|s| !s.is_empty())
                        .context("--config-file expects a path")?;
                    config_path = Some(std::path::absolute(path)?);
                    explicit = true;
                    use_bundled = false;
                }
                "--font" => {
                    args.next();
                    let Some(family) = args.next().filter(|v| !v.trim().is_empty()) else {
                        bail!("--font expects a font family name");
                    };
                    font = Some(family);
                }
                "--font-size" => {
                    args.next();
                    let size = args.next().and_then(|v| v.parse::<f32>().ok());
                    let Some(points) = size.filter(|v| v.is_finite() && *v > 0.0 && *v <= 256.0)
                    else {
                        bail!("--font-size expects a positive number up to 256 points");
                    };
                    font_size = Some(points);
                }
                "--decorations" => {
                    args.next();
                    resize_only = Some(match args.next().as_deref() {
                        Some("full") => false,
                        Some("resize") => true,
                        _ => bail!("--decorations expects full or resize"),
                    });
                }
                "--" => {
                    args.next();
                    break;
                }
                "--background" => {
                    args.next();
                    background = Some(match args.next().as_deref() {
                        Some("opaque") => Background::Opaque,
                        Some("transparent") => Background::Transparent,
                        Some("acrylic") => Background::Acrylic,
                        _ => bail!("--background expects opaque, transparent, or acrylic"),
                    });
                }
                "--opacity" => {
                    args.next();
                    let value = args.next().and_then(|v| v.parse::<f32>().ok());
                    let Some(value) = value.filter(|v| (0.0..=1.0).contains(v)) else {
                        bail!("--opacity expects a number between 0 and 1");
                    };
                    opacity = Some(value);
                }
                option if option.starts_with("--") => bail!("unknown laztty option {option}"),
                _ => break,
            }
            if arg != "--cwd" {
                window_args.extend_from_slice(&raw[start..raw.len() - args.len()]);
            }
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
        let cfg = match (&config_path, &config_text) {
            (Some(path), Some(text)) => config::evaluate(path, text, startup)
                .with_context(|| format!("load {}", path.display()))?,
            _ if bundled => config::evaluate(
                std::path::Path::new("bundled/laztty.lua"),
                include_str!("../../../examples/laztty.lua"),
                startup,
            )?,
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
        let mut command: Vec<_> = args.collect();
        if command.is_empty() {
            command = cfg.default_prog.unwrap_or_else(|| {
                vec![std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())]
            });
            if bundled
                && command.first().is_some_and(|s| {
                    s.eq_ignore_ascii_case("nu") || s.eq_ignore_ascii_case("nu.exe")
                })
                && !nu_available()
            {
                command = vec![std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())];
            }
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
        Ok(Some(Self {
            background,
            bundled_backdrop,
            opacity,
            command,
            cwd,
            window_args,
            launch_menu: cfg.launch_menu,
            color_output: cfg.color_output.unwrap_or(laztty_core::ColorOutput::Auto),
            font: font.or(cfg.font),
            font_size: font_size.or(cfg.font_size).unwrap_or(12.),
            synthetic_bold: cfg.synthetic_bold,
            resize_only: resize_only.unwrap_or(!matches!(
                cfg.window_decorations,
                Some(config::Decorations::Full)
            )),
            keys: KeyMap::new(cfg.keys, cfg.leader).with_context(location)?,
            report_unmodified_auxiliary_buttons: cfg
                .report_unmodified_auxiliary_buttons
                .unwrap_or(true),
            palette: cfg.colors.palette().with_context(location)?,
            config_path,
            config_text,
            start_maximized: cfg.start_maximized,
            show_status_line: cfg.show_status_line,
            initial_grid: (
                cfg.initial_cols.unwrap_or(100),
                cfg.initial_rows.unwrap_or(30),
            ),
            cursor_style: cfg.default_cursor_style,
            blink_rate: cfg.cursor_blink_rate.unwrap_or(500),
        }))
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
    fn example_loads_and_cli_overrides_each_setting() {
        let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/laztty.lua");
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
        assert!(parse(&[]).unwrap().resize_only);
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
        let ctrl = laztty_core::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        assert!(matches!(
            normal.keys.lookup(u16::from(b'C'), ctrl),
            Some(config::Action::CopyOrInterrupt)
        ));
        let ctrl_shift = laztty_core::Modifiers {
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
                    .lookup(key.into(), laztty_core::Modifiers { alt: true, ..ctrl })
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
            "/../../examples/laztty.lua"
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
}
