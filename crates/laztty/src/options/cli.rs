use super::Background;
use crate::config::Decorations;
use clap::{ArgMatches, Args, Command, CommandFactory, Parser, parser::ValueSource};
use laztty_session::SshHost;
use std::path::PathBuf;

const AFTER_HELP: &str = "\
Run laztty view [--cols N] [--rows N] FILE to open a form in this pane.
Run laztty test [all|webview|kgp] to try the graphics features.
Use laztty session --help to create or reconnect to a server-owned terminal.
Use laztty test --help for more options.

Without a configured opacity, opaque uses 1, transparent 0.85 and acrylic 0.2.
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
    pub(super) background: Option<Background>,
    /// Default background opacity, 0 through 1
    #[arg(
        long,
        value_parser = parse_opacity,
        value_name = "NUMBER",
        allow_negative_numbers = true,
        overrides_with = "opacity"
    )]
    pub(super) opacity: Option<f32>,
    /// Font family
    #[arg(long, value_parser = parse_font, value_name = "FAMILY", overrides_with = "font")]
    pub(super) font: Option<String>,
    /// Positive size up to 256 pt
    #[arg(
        long,
        value_parser = parse_font_size,
        value_name = "POINTS",
        allow_negative_numbers = true,
        overrides_with = "font_size"
    )]
    pub(super) font_size: Option<f32>,
    /// Window frame (default: resize)
    #[arg(long, value_enum, overrides_with = "decorations")]
    pub(super) decorations: Option<Decorations>,
    /// Load an explicit Lua configuration
    #[arg(
        long,
        value_parser = parse_path,
        value_name = "PATH",
        overrides_with_all = ["config_file", "no_config"]
    )]
    pub(super) config_file: Option<PathBuf>,
    /// Use built-in settings and CLI options
    #[arg(long, overrides_with_all = ["no_config", "config_file"])]
    pub(super) no_config: bool,
}

#[derive(Clone, Default, Args)]
pub(crate) struct ChildArgs {
    /// Start the child program in this directory
    #[arg(long, value_parser = parse_cwd, value_name = "DIRECTORY", overrides_with = "cwd")]
    pub(super) cwd: Option<PathBuf>,
    /// Open an SSH pane using this OpenSSH host alias
    #[arg(long = "ssh", value_name = "ALIAS", overrides_with = "ssh_host")]
    pub(super) ssh_host: Option<SshHost>,
}

#[derive(Parser)]
#[command(name = "laztty", after_help = AFTER_HELP)]
pub(super) struct Cli {
    #[command(flatten)]
    pub(super) window: WindowArgs,
    #[command(flatten)]
    pub(super) child: ChildArgs,
    /// Child program followed by its arguments
    #[arg(
        trailing_var_arg = true,
        num_args = 0..,
        value_name = "PROGRAM",
        conflicts_with = "ssh_host"
    )]
    pub(super) command: Vec<String>,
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
pub(super) struct ParsedArgs {
    pub(super) window: WindowArgs,
    pub(super) child: ChildArgs,
    pub(super) command: Vec<String>,
    pub(super) window_args: Vec<String>,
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
