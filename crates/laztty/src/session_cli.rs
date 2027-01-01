use crate::{
    attach_cli, host,
    options::{self, ChildArgs, Options, WindowArgs},
    session_bridge,
    session_client::SessionClient,
    session_pipe::Scope,
    session_wire::{Launch, Reply, Request},
};
use anyhow::{Context, Result, bail, ensure};
use clap::{
    ArgGroup, Args, CommandFactory, FromArgMatches, Parser, Subcommand,
    error::{ContextKind, ContextValue, ErrorKind},
};
use laztty_session::{SshDestination, SshHost};
use std::{ffi::OsString, process::ExitCode};
use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};

mod control;
pub(crate) mod launch;
mod recovery;
#[cfg(test)]
mod tests;
mod view_control;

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
        /// Enable direct QUIC for this session on a specific host IP:port.
        #[arg(long, requires = "ssh_share")]
        quic_listen: Option<std::net::SocketAddr>,
        #[command(flatten)]
        window: WindowArgs,
        #[command(flatten)]
        child: Box<ChildArgs>,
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
        /// Remote session transport (default: ssh).
        #[arg(long, requires = "via_ssh", value_enum)]
        transport: Option<crate::session_client::remote::Transport>,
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
    /// List or invoke actions on an explicit local GUI view.
    View(view_control::ViewArgs),
    /// List the session's panes as JSON.
    Panes {
        #[command(flatten)]
        target: control::ControlTarget,
    },
    /// Split an existing pane and print the new tab and pane IDs as JSON.
    Split {
        #[command(flatten)]
        target: control::ControlTarget,
        #[arg(long, value_name = "ID")]
        pane_id: Option<u64>,
        #[command(flatten)]
        direction: control::DirectionArgs,
        #[arg(long)]
        select: bool,
        #[command(flatten)]
        launch: control::LaunchArgs,
    },
    /// Open a tab and print its tab and pane IDs as JSON.
    NewTab {
        #[command(flatten)]
        target: control::ControlTarget,
        #[arg(long)]
        pane_id: Option<u64>,
        #[arg(long)]
        select: bool,
        /// Open an SSH pane on the host using its configured OpenSSH alias.
        #[arg(long = "ssh-host", conflicts_with = "argv")]
        ssh_host: Option<SshHost>,
        #[command(flatten)]
        launch: control::LaunchArgs,
    },
    /// Move the view focused on this pane to a neighboring pane.
    Focus {
        #[command(flatten)]
        target: control::PaneTarget,
        #[command(flatten)]
        direction: control::DirectionArgs,
    },
    /// Move the divider next to a pane by the specified positive cell count.
    Resize {
        #[command(flatten)]
        target: control::PaneTarget,
        #[command(flatten)]
        direction: control::DirectionArgs,
        #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
        cells: i32,
    },
    /// Select a tab in the uniquely focused view of the source pane.
    #[command(group(ArgGroup::new("tab_target").required(true).args(["tab_id", "offset"])))]
    ActivateTab {
        #[command(flatten)]
        target: control::PaneTarget,
        #[arg(long)]
        tab_id: Option<u64>,
        #[arg(long, allow_hyphen_values = true)]
        offset: Option<i32>,
    },
    /// Close a pane, terminating its child.
    ClosePane {
        #[command(flatten)]
        target: control::PaneTarget,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Close the tab containing this pane.
    CloseTab {
        #[command(flatten)]
        target: control::PaneTarget,
        #[arg(long, required = true)]
        yes: bool,
    },
    /// Clear this pane's scrollback, without clearing its live screen.
    ClearScrollback {
        #[command(flatten)]
        target: control::PaneTarget,
    },
    /// Send literal text to a pane's terminal input (not display output).
    SendText {
        #[command(flatten)]
        target: control::PaneTarget,
        #[arg(long)]
        text: String,
    },
    /// Return recent physical terminal rows as JSON without moving any view.
    GetText {
        #[command(flatten)]
        target: control::PaneTarget,
        /// Total rows from the end of history and live screen; omit for live screen only.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10000))]
        lines: Option<u32>,
    },
    /// Exchange newline-delimited UTF-8 JSON over stdin and stdout.
    Control {
        #[command(flatten)]
        target: control::ControlTarget,
        #[arg(long, required = true)]
        stdio: bool,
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

fn detach_before_dispatch(
    command: &SessionCommand,
    pending: bool,
    detach: impl FnOnce() -> Option<Result<()>>,
) -> Result<bool> {
    if opens_window(command)
        && !pending
        && let Some(result) = detach()
    {
        result?;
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
    if detach_before_dispatch(&command, launch::pending(), || {
        crate::interactive_window_command().map(launch::start)
    })? {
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
            let names = target.into_target().list()?;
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
            quic_listen,
            window,
            child,
            argv,
        } => {
            let options = Options::from_window_and_child(window, *child, argv, window_args)?;
            let scope = local_scope(ssh_share);
            let launch = new_launch(&options, scope, crate::session_pipe::can_persist)?;
            let request = match quic_listen {
                Some(listen) => Request::CreateShared {
                    name,
                    launch,
                    listen,
                },
                None => Request::Create { name, launch },
            };
            open_session_window(Target::Local(scope), request, options, true, false)
        }
        SessionCommand::Attach {
            name,
            target,
            take_size,
            transport,
            window,
        } => {
            let options = Options::from_window(window, window_args)?;
            let target = target.into_target();
            if let Target::Ssh(host) = target {
                let mut filter = options.shell_handlers.filter();
                filter.desktop_notifications = true;
                return host::run_connecting(options, move || {
                    crate::session_pipe::verify_runtime()?;
                    crate::session_client::remote::Remote::new(
                        host,
                        name,
                        transport.unwrap_or_default(),
                    )?
                    .connect(filter, None, take_size, Default::default())
                });
            }
            open_session_window(target, Request::Attach { name }, options, false, take_size)
        }
        SessionCommand::View(args) => view_control::run(args),
        command => execute_control(command),
    }
}

fn execute_control(command: SessionCommand) -> Result<()> {
    use crate::session_wire::Control;
    match command {
        SessionCommand::Panes { target } => target.resolve()?.request(Control::Panes {}),
        SessionCommand::Split {
            target,
            pane_id,
            direction,
            select,
            launch,
        } => target
            .resolve()?
            .split(pane_id, direction.into_direction(), select, launch),
        SessionCommand::NewTab {
            target,
            pane_id,
            select,
            ssh_host,
            launch,
        } => target.resolve()?.new_tab(pane_id, select, ssh_host, launch),
        SessionCommand::Focus { target, direction } => target.request(|pane_id| Control::Focus {
            pane_id,
            direction: direction.into_direction(),
        }),
        SessionCommand::Resize {
            target,
            direction,
            cells,
        } => target.request(|pane_id| Control::Resize {
            pane_id,
            direction: direction.into_direction(),
            cells,
        }),
        SessionCommand::ActivateTab {
            target,
            tab_id,
            offset,
        } => target.request(|pane_id| match (tab_id, offset) {
            (Some(tab_id), _) => Control::ActivateTab { pane_id, tab_id },
            (_, Some(offset)) => Control::ActivateTabRelative { pane_id, offset },
            _ => unreachable!("clap requires a tab selector"),
        }),
        SessionCommand::ClosePane { target, .. } => {
            target.request(|pane_id| Control::ClosePane { pane_id })
        }
        SessionCommand::CloseTab { target, .. } => {
            target.request(|pane_id| Control::CloseTab { pane_id })
        }
        SessionCommand::ClearScrollback { target } => {
            target.request(|pane_id| Control::ClearScrollback { pane_id })
        }
        SessionCommand::SendText { target, text } => {
            target.request(|pane_id| Control::SendText { pane_id, text })
        }
        SessionCommand::GetText { target, lines } => {
            target.request(|pane_id| Control::GetText { pane_id, lines })
        }
        SessionCommand::Control { target, .. } => target.resolve()?.stdio(),
        _ => unreachable!("non-control command"),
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
    let mut filter = options.shell_handlers.filter();
    filter.desktop_notifications = true;

    host::run_connecting(options, move || {
        // Hashing the runtime is slow. Overlap it with GUI startup, but finish it
        // before contacting or starting any server.
        crate::session_pipe::verify_runtime()?;
        target.with_connection(start, move |mut client| {
            client.execute(request)?;
            client.configure_window(filter, take_size)?;
            Ok(client)
        })
    })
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
        launch.resume_auto = false;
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
        resume_auto: scope == Scope::Logon && options.program_resume && options.resume_auto,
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
        terminal_settings: options.terminal_settings.clone(),
        shell_env: options.shell_env.clone(),
        style: Some(options.launch_style()),
    })
}
