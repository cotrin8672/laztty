use crate::{
    attach_cli, gui,
    options::Options,
    session_client::SessionClient,
    session_wire::{Launch, LaunchStyle, Reply, Request},
};
use anyhow::{Context, Result, bail, ensure};
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, PIPE_ENV, TOKEN_ENV};
use std::collections::BTreeSet;
use windows_sys::Win32::System::Console::STD_OUTPUT_HANDLE;

mod control;

const HELP: &str = "\
laztty session new NAME [GUI options] [-- PROGRAM ARG ...]
laztty session attach NAME [--take-size] [GUI options]
laztty session list
laztty session close NAME
laztty session panes NAME
laztty session split NAME --pane-id ID <--left|--right|--up|--down> [--cwd DIR] [-- PROGRAM ARG ...]
laztty session new-tab NAME [--cwd DIR] [-- PROGRAM ARG ...]
laztty session control NAME --stdio [--session-id ID]

Closing the window detaches. To terminate the session and its children, use session close.
";

pub fn run(mut args: impl Iterator<Item = String>) -> Result<()> {
    let action = args.next();
    match action.as_deref() {
        None | Some("--help" | "-h") => {
            attach_cli(STD_OUTPUT_HANDLE);
            print!("{HELP}");
        }
        Some("list") => {
            ensure!(args.next().is_none(), "usage: laztty session list");
            let names = match SessionClient::connect(false) {
                Ok(mut client) => match client.request(Request::List)? {
                    Reply::Sessions(names) => names,
                    _ => bail!("unexpected session list response"),
                },
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
                {
                    Vec::new()
                }
                Err(error) => return Err(error),
            };
            attach_cli(STD_OUTPUT_HANDLE);
            println!("{}", serde_json::to_string(&names)?);
        }
        Some("close") => {
            let name = args.next().context("usage: laztty session close NAME")?;
            ensure!(args.next().is_none(), "usage: laztty session close NAME");
            SessionClient::connect(false)?.execute(Request::Close { name })?;
        }
        Some(verb @ ("panes" | "split" | "new-tab" | "control")) => control::run(verb, args)?,
        Some(verb @ ("new" | "attach")) => {
            let name = args.next().context("a session name is required")?;
            let mut args = args.peekable();
            let take_size = verb == "attach" && args.next_if(|arg| arg == "--take-size").is_some();
            let Some(options) = Options::parse(args)? else {
                attach_cli(STD_OUTPUT_HANDLE);
                print!("{HELP}\n{}", crate::options::help());
                return Ok(());
            };
            let new = verb == "new";
            let request = if new {
                Request::Create {
                    name,
                    launch: launch(&options)?,
                }
            } else {
                Request::Attach { name }
            };
            let mut client = SessionClient::connect(new)?;
            client.execute(request)?;
            let names: BTreeSet<_> = options
                .user_var_handlers
                .names()
                .map(str::to_owned)
                .collect();
            if !names.is_empty() {
                client.execute(Request::WatchUserVars { names })?;
            }
            if take_size {
                client.execute(Request::Command {
                    layout: None,
                    command: crate::session_wire::Command::TakeSize,
                })?;
            }
            gui::run(options, Some(client))?;
        }
        Some(other) => bail!("unknown session command {other:?}\n{HELP}"),
    }
    Ok(())
}

fn launch(options: &Options) -> Result<Launch> {
    let mut env = Vec::new();
    for (key, value) in std::env::vars_os() {
        let key = key
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-Unicode environment key"))?;
        if key.starts_with('=')
            || [PIPE_ENV, TOKEN_ENV, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV]
                .iter()
                .any(|private| key.eq_ignore_ascii_case(private))
        {
            continue;
        }
        let value = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-Unicode value for {key}"))?;
        env.push((key, value));
    }
    let (cursor, cursor_blinking) = options.cursor_style.terminal();
    let palette = &options.palette;
    Ok(Launch {
        argv: options.command.clone(),
        default_command: options.default_command.clone(),
        cwd: options
            .cwd
            .to_str()
            .context("non-Unicode session directory")?
            .to_owned(),
        env,
        grid: options.initial_grid,
        cell_px: (8, 16),
        color: options.color_output,
        style: Some(LaunchStyle {
            foreground: palette.foreground,
            background: palette.background,
            ansi: palette.ansi,
            cursor,
            cursor_blinking,
            cursor_foreground: palette.cursor_fg,
            cursor_background: palette.cursor_bg,
            cursor_border: palette.cursor_border,
        }),
    })
}
