use crate::config::{self, KeyMap, Palette};
use anyhow::Context;
use anyhow::{Result, bail, ensure};
use std::path::PathBuf;

pub const HELP: &str = "\
Usage: laztty [OPTIONS] [--] [PROGRAM [ARGS...]]

  --background opaque|transparent|acrylic   Background material (default: opaque)
  --opacity NUMBER                         Default background opacity, 0 through 1
  --font FAMILY                            DirectWrite font family
  --font-size POINTS                       Positive size up to 256 pt (default: 12)
  --decorations full|resize                Window frame (default: resize)
  --config-file PATH                       Load an explicit Lua configuration
  --no-config                              Use built-in settings and CLI options
  -h, --help                               Print this help

Opacity defaults to 1 for opaque, 0.85 for transparent and 0.55 for acrylic.
Opacity below 1 selects transparent when no background material is specified.
Use Alt+left drag to move a resize-only window and Alt+F4 to close it.
PROGRAM defaults to COMSPEC (normally cmd.exe).";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Opaque,
    Transparent,
    Acrylic,
}

pub struct Options {
    pub background: Background,
    pub opacity: f32,
    pub command: Vec<String>,
    pub color_output: laztty_core::ColorOutput,
    pub font: Option<String>,
    pub font_size: f32,
    pub resize_only: bool,
    pub keys: KeyMap,
    pub palette: Palette,
    pub config_path: Option<PathBuf>,
    pub config_text: Option<String>,
}

impl Options {
    /// Returns None when the caller should print command-line help.
    pub fn parse(args: impl Iterator<Item = String>) -> Result<Option<Self>> {
        Self::load(args, true)
    }
    pub fn load(args: impl Iterator<Item = String>, startup: bool) -> Result<Option<Self>> {
        let mut args = args.peekable();
        let mut background = None;
        let mut opacity = None;
        let mut font = None;
        let mut font_size = None;
        let mut resize_only = None;
        let mut config_path = config::default_path();
        let mut explicit = false;
        while let Some(arg) = args.peek() {
            match arg.as_str() {
                "--help" | "-h" => return Ok(None),
                "--no-config" => {
                    args.next();
                    config_path = None;
                    explicit = false;
                }
                "--config-file" => {
                    args.next();
                    let path = args
                        .next()
                        .filter(|s| !s.is_empty())
                        .context("--config-file expects a path")?;
                    config_path = Some(std::path::absolute(path)?);
                    explicit = true;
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
        }
        let config_text = match &config_path {
            Some(path) => match std::fs::read_to_string(path) {
                Ok(text) => Some(text),
                Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
            },
            None => None,
        };
        let cfg = match (&config_path, &config_text) {
            (Some(path), Some(text)) => config::evaluate(path, text, startup)
                .with_context(|| format!("load {}", path.display()))?,
            _ => config::Config::default(),
        };
        let opacity = opacity.or(if background == Some(Background::Opaque) {
            None
        } else {
            cfg.window_background_opacity
        });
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
            opacity,
            command,
            color_output: cfg.color_output.unwrap_or(laztty_core::ColorOutput::Auto),
            font: font.or(cfg.font),
            font_size: font_size.or(cfg.font_size).unwrap_or(12.),
            resize_only: resize_only.unwrap_or(!matches!(
                cfg.window_decorations,
                Some(config::Decorations::Full)
            )),
            keys: KeyMap::new(cfg.keys).with_context(location)?,
            palette: cfg.colors.palette().with_context(location)?,
            config_path,
            config_text,
        }))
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
}
