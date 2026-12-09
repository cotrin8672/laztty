use crate::{
    attach_cli, gui,
    options::Options,
    session_bridge,
    session_client::SessionClient,
    session_pipe::Scope,
    session_wire::{Launch, LaunchStyle, Reply, Request},
};
use anyhow::{Context, Result, bail, ensure};
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, PIPE_ENV, TOKEN_ENV};
use std::{collections::BTreeSet, iter::Peekable};
use windows_sys::Win32::System::Console::STD_OUTPUT_HANDLE;

mod control;

const HELP: &str = "\
laztty session new NAME [--ssh-share] [GUI options] [-- PROGRAM ARG ...]
laztty session attach NAME [--take-size] [--ssh HOST | --ssh-share] [GUI options]
laztty session list [--ssh HOST | --ssh-share]
laztty session close NAME [--ssh-share]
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
            let mut args = args.peekable();
            let (target, _) = session_flags(&mut args, true, false)?;
            ensure!(
                args.next().is_none(),
                "usage: laztty session list [--ssh HOST | --ssh-share]"
            );
            let names =
                match target.with_connection(false, |mut client| client.request(Request::List)) {
                    Ok(Reply::Sessions(names)) => names,
                    Ok(_) => bail!("unexpected session list response"),
                    Err(error)
                        if matches!(target, Target::Local(_))
                            && error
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
            let mut args = args.peekable();
            let (target, _) = session_flags(&mut args, false, false)?;
            ensure!(
                args.next().is_none(),
                "usage: laztty session close NAME [--ssh-share]"
            );
            target.with_connection(false, move |mut client| {
                client.execute(Request::Close { name })
            })?;
        }
        Some(verb @ ("panes" | "split" | "new-tab" | "control")) => control::run(verb, args)?,
        Some(verb @ ("new" | "attach")) => {
            let name = args.next().context("a session name is required")?;
            let mut args = args.peekable();
            let new = verb == "new";
            let (target, take_size) = session_flags(&mut args, !new, !new)?;
            let Some(options) = Options::parse(args)? else {
                attach_cli(STD_OUTPUT_HANDLE);
                print!("{HELP}\n{}", crate::options::help());
                return Ok(());
            };
            ensure!(
                new || options.ssh_host.is_none(),
                "put --ssh HOST before GUI options when attaching to a session"
            );
            let request = if new {
                Request::Create {
                    name,
                    launch: launch(&options)?,
                }
            } else {
                Request::Attach { name }
            };
            let names: BTreeSet<_> = options
                .user_var_handlers
                .names()
                .map(str::to_owned)
                .collect();
            let ssh = matches!(target, Target::Ssh(_));
            let client = target.with_connection(new, move |mut client| {
                client.execute(request)?;
                if !names.is_empty() {
                    client.execute(Request::WatchUserVars { names })?;
                }
                if take_size {
                    client.execute(Request::Command {
                        layout: None,
                        command: crate::session_wire::Command::TakeSize,
                    })?;
                }
                if ssh {
                    client.prepare_window()?;
                }
                Ok(client)
            })?;
            gui::run(options, Some(client))?;
        }
        Some(other) => bail!("unknown session command {other:?}\n{HELP}"),
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Local(Scope),
    Ssh(String),
}

impl Target {
    fn with_connection<T: Send + 'static>(
        &self,
        start: bool,
        prepare: impl FnOnce(SessionClient) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        match self {
            Self::Local(scope) => prepare(SessionClient::connect(*scope, start)?),
            Self::Ssh(host) => {
                ensure!(!start, "start shared sessions on the Windows host");
                session_bridge::with_connection(host, prepare)
            }
        }
    }
}

fn session_flags(
    args: &mut Peekable<impl Iterator<Item = String>>,
    allow_ssh: bool,
    allow_take_size: bool,
) -> Result<(Target, bool)> {
    let mut target = Target::Local(Scope::Logon);
    let mut take_size = false;
    loop {
        match args.peek().map(String::as_str) {
            Some("--ssh-share") => {
                args.next();
                ensure!(
                    target == Target::Local(Scope::Logon),
                    "choose one session connection target"
                );
                target = Target::Local(Scope::SshShare);
            }
            Some(arg) if allow_ssh && (arg == "--ssh" || arg.starts_with("--ssh=")) => {
                let arg = args.next().unwrap();
                ensure!(
                    target == Target::Local(Scope::Logon),
                    "choose one session connection target"
                );
                let host = match arg.strip_prefix("--ssh=") {
                    Some(host) => host.to_owned(),
                    None => args.next().context("--ssh requires a host")?,
                };
                target = Target::Ssh(host);
            }
            Some("--take-size") if allow_take_size => {
                args.next();
                ensure!(!take_size, "supply --take-size once");
                take_size = true;
            }
            _ => return Ok((target, take_size)),
        }
    }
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
        ssh_host: options.ssh_host.clone(),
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
        kitty_graphics: options.kitty_graphics,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_target_flags_precede_gui_options_and_child_arguments() {
        for flags in [
            ["--ssh", "host", "--take-size"],
            ["--take-size", "--ssh", "host"],
        ] {
            let mut args = flags
                .into_iter()
                .chain(["--no-config"])
                .map(str::to_owned)
                .peekable();
            assert_eq!(
                session_flags(&mut args, true, true).unwrap(),
                (Target::Ssh("host".into()), true)
            );
            assert_eq!(args.next().as_deref(), Some("--no-config"));
        }
        let mut args = ["--ssh-share", "--", "--ssh-share"]
            .map(str::to_owned)
            .into_iter()
            .peekable();
        assert_eq!(
            session_flags(&mut args, false, false).unwrap(),
            (Target::Local(Scope::SshShare), false)
        );
        assert_eq!(args.collect::<Vec<_>>(), ["--", "--ssh-share"]);
        let mut args = ["--ssh-share", "--ssh", "host"]
            .map(str::to_owned)
            .into_iter()
            .peekable();
        assert!(session_flags(&mut args, true, true).is_err());
    }
}
