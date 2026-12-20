use crate::{
    attach_cli, host,
    options::{self, ChildArgs, Options, WindowArgs},
    session_bridge,
    session_client::SessionClient,
    session_pipe::{Scope, generations},
    session_wire::{Launch, Reply, Request},
};
use anyhow::{Context, Result, bail, ensure};
use clap::{
    ArgGroup, Args, CommandFactory, FromArgMatches, Parser, Subcommand,
    error::{ContextKind, ContextValue, ErrorKind},
};
use laztty_session::{Direction, SshDestination};
use std::{ffi::OsString, process::ExitCode};
use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};

mod control;
pub(crate) mod launch;
mod recovery;
#[cfg(test)]
mod tests;

const SESSION_AFTER_HELP: &str =
    "Closing the window detaches. To terminate the session and its children, use session close.";

#[derive(Parser)]
#[command(
    name = "laztty session",
    disable_help_subcommand = true,
    after_help = SESSION_AFTER_HELP
)]
struct SessionCli {
    #[command(subcommand)]
    command: Option<SessionCommand>,
}

#[derive(Clone, Debug, Default, Args)]
struct RemoteTargetArgs {
    /// Connect to a shared session server on this OpenSSH destination.
    #[arg(long = "via-ssh", value_name = "TARGET", conflicts_with = "ssh_share")]
    via_ssh: Option<SshDestination>,
    /// Connect to the local SSH-shared session server.
    #[arg(long, conflicts_with = "via_ssh")]
    ssh_share: bool,
}

impl RemoteTargetArgs {
    fn is_logon(&self) -> bool {
        self.via_ssh.is_none() && !self.ssh_share
    }

    fn into_target(self) -> Target {
        if let Some(host) = self.via_ssh {
            Target::Ssh(host)
        } else if self.ssh_share {
            Target::Local(Scope::SshShare)
        } else {
            Target::Local(Scope::Logon)
        }
    }
}

#[derive(Subcommand)]
enum SessionCommand {
    /// Create a named session and open a window attached to it.
    New {
        name: String,
        /// Start or use the local SSH-shared session server.
        #[arg(long)]
        ssh_share: bool,
        #[command(flatten)]
        window: WindowArgs,
        #[command(flatten)]
        child: ChildArgs,
        /// Child program followed by its arguments.
        #[arg(last = true, value_name = "PROGRAM", conflicts_with = "ssh_host")]
        argv: Vec<String>,
    },
    /// Attach a window to an existing named session.
    Attach {
        name: String,
        #[command(flatten)]
        target: RemoteTargetArgs,
        /// Resize the session to match this window.
        #[arg(long)]
        take_size: bool,
        #[command(flatten)]
        window: WindowArgs,
    },
    /// List running named sessions as JSON.
    List {
        #[command(flatten)]
        target: RemoteTargetArgs,
    },
    /// Restore a saved local workspace with fresh shells.
    #[command(group(ArgGroup::new("workspace").required(true).args(["name", "list"])))]
    Recover {
        name: Option<String>,
        /// List recoverable local workspaces as JSON.
        #[arg(long, conflicts_with = "WindowArgs")]
        list: bool,
        /// Permanently discard the named saved workspace without opening it.
        #[arg(long, requires = "name", conflicts_with_all = ["list", "WindowArgs"])]
        discard: bool,
        #[command(flatten)]
        window: WindowArgs,
    },
    /// Terminate a named session and its child processes.
    Close {
        name: String,
        #[command(flatten)]
        target: RemoteTargetArgs,
    },
    /// Save every workspace and stop the selected signed local runtime.
    #[command(hide = true)]
    SaveAndExit { generation: String },
    /// List the session's panes as JSON.
    Panes {
        name: String,
        #[command(flatten)]
        target: RemoteTargetArgs,
    },
    /// Split an existing pane and print the new tab and pane IDs as JSON.
    #[command(group(ArgGroup::new("direction").required(true).args(["left", "right", "up", "down"])))]
    Split {
        name: String,
        #[command(flatten)]
        target: RemoteTargetArgs,
        #[arg(long, value_name = "ID")]
        pane_id: u64,
        #[arg(long)]
        left: bool,
        #[arg(long)]
        right: bool,
        #[arg(long)]
        up: bool,
        #[arg(long)]
        down: bool,
        #[command(flatten)]
        launch: control::LaunchArgs,
    },
    /// Open a tab and print its tab and pane IDs as JSON.
    NewTab {
        name: String,
        #[command(flatten)]
        target: RemoteTargetArgs,
        #[command(flatten)]
        launch: control::LaunchArgs,
    },
    /// Exchange newline-delimited UTF-8 JSON over stdin and stdout.
    Control {
        name: String,
        #[command(flatten)]
        target: RemoteTargetArgs,
        #[arg(long, required = true)]
        stdio: bool,
        /// Bind the requests to a specific instance of the named session.
        #[arg(long, value_name = "ID")]
        session_id: Option<String>,
    },
}

enum ParsedSession {
    Help(String),
    Command {
        command: SessionCommand,
        window_args: Vec<String>,
    },
}

fn parse(args: impl Iterator<Item = String>) -> std::result::Result<ParsedSession, clap::Error> {
    let mut parser = SessionCli::command();
    let mut args = args.peekable();
    let subcommand = args.peek().cloned();
    let matches = match parser
        .try_get_matches_from_mut(std::iter::once("laztty session".to_owned()).chain(args))
    {
        Ok(matches) => matches,
        Err(error) if error.kind() == ErrorKind::DisplayHelp => {
            return Ok(ParsedSession::Help(error.to_string()));
        }
        Err(mut error) => {
            if error.kind() == ErrorKind::UnknownArgument
                && matches!(error.get(ContextKind::InvalidArg), Some(ContextValue::String(arg)) if arg == "--ssh")
                && let Some(command) = subcommand.and_then(|name| parser.find_subcommand_mut(name))
                && command
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some("via-ssh"))
            {
                // Clap builds usage from its suggestion; render clean usage rather than --ssh-share.
                error.insert(
                    ContextKind::SuggestedArg,
                    ContextValue::String("--via-ssh".into()),
                );
                error.insert(
                    ContextKind::Usage,
                    ContextValue::StyledStr(command.render_usage()),
                );
            }
            return Err(error);
        }
    };
    let cli = SessionCli::from_arg_matches(&matches)?;
    match cli.command {
        Some(command) => {
            let window_args = match &command {
                SessionCommand::New { .. }
                | SessionCommand::Attach { .. }
                | SessionCommand::Recover { .. } => matches
                    .subcommand()
                    .map(|(_, sub)| options::extract_window_args(sub))
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            Ok(ParsedSession::Command {
                command,
                window_args,
            })
        }
        None => Ok(ParsedSession::Help(
            SessionCli::command().render_help().to_string(),
        )),
    }
}

pub fn run(args: impl Iterator<Item = String>) -> ExitCode {
    let mut args = args.peekable();
    if args.next_if(|arg| arg == "__generation-list").is_some() {
        return match (args.next(), args.next()) {
            (Some(binding), None) if generations::generation_list(&binding).is_ok() => {
                ExitCode::SUCCESS
            }
            _ => ExitCode::from(2),
        };
    }
    if args.next_if(|arg| arg == "__generation").is_some()
        && args
            .next()
            .is_none_or(|binding| generations::routed(&binding).is_err())
    {
        return ExitCode::from(2);
    }
    let (command, window_args) = match parse(args) {
        Ok(ParsedSession::Help(help)) => {
            attach_cli(STD_OUTPUT_HANDLE);
            print!("{help}");
            return ExitCode::SUCCESS;
        }
        Ok(ParsedSession::Command {
            command,
            window_args,
        }) => (command, window_args),
        Err(error) => {
            let message = error.to_string();
            if attach_cli(STD_ERROR_HANDLE) {
                // Direct CLI stderr output expected by users and session E2E tests.
                eprint!("{message}");
            } else {
                host::show_error(message.trim_end());
            }
            return ExitCode::from(2);
        }
    };
    match execute(command, window_args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if launch::notify(Err(format!("{error:#}"))) {
                return ExitCode::FAILURE;
            }
            let message = format!("laztty session: {error:#}");
            if attach_cli(STD_ERROR_HANDLE) {
                // Direct CLI stderr output expected by users and session E2E tests.
                eprintln!("{message}");
            } else {
                host::show_error(&message);
            }
            ExitCode::FAILURE
        }
    }
}

fn destination(command: &SessionCommand) -> Option<generations::Destination<'_>> {
    let name = match command {
        SessionCommand::Attach { name, target, .. }
        | SessionCommand::Close { name, target }
        | SessionCommand::Panes { name, target }
        | SessionCommand::Split { name, target, .. }
        | SessionCommand::NewTab { name, target, .. }
        | SessionCommand::Control { name, target, .. }
            if target.is_logon() =>
        {
            name
        }
        SessionCommand::Recover {
            name: Some(name), ..
        } => {
            return Some(generations::Destination::Saved(name));
        }
        _ => return None,
    };
    Some(generations::Destination::Running(name))
}

fn route_before_dispatch(
    command: &SessionCommand,
    pending: bool,
    detach: impl FnOnce() -> Option<Result<()>>,
    forward: impl FnOnce(Option<generations::Destination<'_>>, bool) -> Result<bool>,
    notify_forwarded: impl FnOnce(),
) -> Result<bool> {
    if opens_window(command)
        && !pending
        && let Some(result) = detach()
    {
        result?;
        return Ok(true);
    }
    if forward(destination(command), pending)? {
        if pending {
            notify_forwarded();
        }
        return Ok(true);
    }
    Ok(false)
}

fn execute(command: SessionCommand, window_args: Vec<String>) -> Result<()> {
    if matches!(command, SessionCommand::Recover { .. }) {
        ensure!(
            crate::session_pipe::can_persist()?,
            "workspace storage requires medium integrity. Run session recover without elevation."
        );
    }
    if route_before_dispatch(
        &command,
        launch::pending(),
        || crate::interactive_window_command().map(launch::start),
        |dest, detached| {
            generations::forward_existing(dest, detached, || Target::Local(Scope::Logon).list())
        },
        || {
            launch::notify(Ok(()));
        },
    )? {
        return Ok(());
    }
    match command {
        SessionCommand::SaveAndExit { generation } => {
            crate::session_pipe::stop_generation(&generation)
        }
        SessionCommand::Recover {
            name,
            discard,
            window,
            ..
        } => recovery::run(name, discard, window, window_args),
        SessionCommand::List { target } => {
            let target = target.into_target();
            let mut names = target.list()?;
            if matches!(target, Target::Local(Scope::Logon)) {
                generations::Catalog::load(false).merge_names(&mut names);
            }
            attach_cli(STD_OUTPUT_HANDLE);
            println!("{}", serde_json::to_string(&names)?);
            Ok(())
        }
        SessionCommand::Close { name, target } => target
            .into_target()
            .with_connection(false, move |mut client| {
                client.execute(Request::Close { name })
            }),
        SessionCommand::New {
            name,
            ssh_share,
            window,
            child,
            argv,
        } => {
            let options = Options::from_window_and_child(window, child, argv, window_args)?;
            let scope = local_scope(ssh_share);
            let request = Request::Create {
                name,
                launch: new_launch(&options, scope, crate::session_pipe::can_persist)?,
            };
            open_session_window(Target::Local(scope), request, options, true, false)
        }
        SessionCommand::Attach {
            name,
            target,
            take_size,
            window,
        } => {
            let options = Options::from_window(window, window_args)?;
            let request = Request::Attach { name };
            open_session_window(target.into_target(), request, options, false, take_size)
        }
        SessionCommand::Panes { name, target } => control::panes(target.into_target(), name),
        SessionCommand::Split {
            name,
            target,
            pane_id,
            left,
            right,
            up,
            down: _,
            launch,
        } => {
            let direction = if left {
                Direction::Left
            } else if right {
                Direction::Right
            } else if up {
                Direction::Above
            } else {
                Direction::Below
            };
            control::split(target.into_target(), name, pane_id, direction, launch)
        }
        SessionCommand::NewTab {
            name,
            target,
            launch,
        } => control::new_tab(target.into_target(), name, launch),
        SessionCommand::Control {
            name,
            target,
            session_id,
            ..
        } => control::run_stdio(target.into_target(), name, session_id),
    }
}

fn opens_window(command: &SessionCommand) -> bool {
    matches!(
        command,
        SessionCommand::New { .. }
            | SessionCommand::Attach { .. }
            | SessionCommand::Recover {
                name: Some(_),
                discard: false,
                ..
            }
    )
}

fn local_scope(ssh_share: bool) -> Scope {
    if ssh_share {
        Scope::SshShare
    } else {
        Scope::Logon
    }
}

pub(crate) fn open_default(options: Options) -> Result<()> {
    let scope = Scope::Logon;
    let request = ordinary_request(
        &options,
        matches!(crate::session_pipe::elevated(), Ok(false)) && crate::session_pipe::can_persist()?,
    )?;
    open_session_window(Target::Local(scope), request, options, true, false)
}

fn ordinary_request(options: &Options, can_resume: bool) -> Result<Request> {
    let launch = new_launch(options, Scope::Logon, || Ok(can_resume))?;
    Ok(Request::CreateAuto { launch })
}

fn open_session_window(
    target: Target,
    request: Request,
    options: Options,
    start: bool,
    take_size: bool,
) -> Result<()> {
    let filter = options.shell_handlers.filter();
    let ssh = matches!(target, Target::Ssh(_));
    host::run_connecting(options, move || {
        target.with_connection(start, move |mut client| {
            attach_window(&mut client, request, filter)?;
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
        })
    })
}

fn attach_window(
    client: &mut SessionClient,
    request: Request,
    filter: crate::session_wire::ShellEventFilter,
) -> Result<()> {
    client.execute(request)?;
    if !filter.is_empty() {
        client.execute(Request::WatchShellEvents(filter))?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Local(Scope),
    Ssh(SshDestination),
}

impl Target {
    fn list(&self) -> Result<Vec<String>> {
        self.list_response(self.with_connection(false, |mut client| client.request(Request::List)))
    }

    fn list_response(&self, response: Result<Reply>) -> Result<Vec<String>> {
        match response {
            Ok(Reply::Sessions(names)) => Ok(names),
            Ok(_) => bail!("unexpected session list response"),
            Err(error)
                if matches!(self, Target::Local(_))
                    && error.is::<crate::session_pipe::ServerNotRunning>() =>
            {
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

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

fn launch_environment(
    vars: impl Iterator<Item = (OsString, OsString)>,
) -> Result<Vec<(String, String)>> {
    let mut env = Vec::new();
    for (key, value) in vars {
        let key = key
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-Unicode environment key"))?;
        if key.starts_with('=') || key.eq_ignore_ascii_case(laztty_terminal_api::RESUME_TOKEN_ENV) {
            continue;
        }
        let value = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-Unicode value for {key}"))?;
        env.push((key, value));
    }
    Ok(env)
}

fn new_launch(
    options: &Options,
    scope: Scope,
    can_persist: impl FnOnce() -> Result<bool>,
) -> Result<Launch> {
    let mut launch = launch(options, scope)?;
    // Only a new session can safely fall back to off. Recovery in off mode
    // would discard saved candidates. Keep server compatibility checks intact.
    if launch.program_resume && !can_persist()? {
        launch.program_resume = false;
        launch.resume_rules.clear();
    }
    Ok(launch)
}

fn launch(options: &Options, scope: Scope) -> Result<Launch> {
    let env = launch_environment(std::env::vars_os())?;
    Ok(Launch {
        argv: options.command.clone(),
        ssh_host: options.ssh_host.clone(),
        default_command: options.default_command.clone(),
        program_resume: scope == Scope::Logon && options.program_resume,
        resume_rules: if scope == Scope::Logon {
            options.resume_rules.clone()
        } else {
            Vec::new()
        },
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
        style: Some(options.launch_style()),
    })
}
