use crate::{
    attach_cli,
    config::Direction,
    session_client::SessionClient,
    session_pipe::Scope,
    session_wire::{Control, ControlReply, Reply, Request},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{ArgGroup, Args, Parser, Subcommand, error::ErrorKind};
use serde::Serialize;
use std::io::{self, BufRead, Read, Write};
use windows_sys::Win32::System::Console::{STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

const MAX_REQUEST_BYTES: usize = 256 * 1024;

#[derive(Parser)]
#[command(name = "laztty session", disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the session's panes as JSON.
    Panes { name: String },
    /// Split an existing pane and print the new tab and pane IDs as JSON.
    #[command(group(ArgGroup::new("direction").required(true).args(["left", "right", "up", "down"])))]
    Split {
        name: String,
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
        launch: LaunchArgs,
    },
    /// Open a tab and print its tab and pane IDs as JSON.
    NewTab {
        name: String,
        #[command(flatten)]
        launch: LaunchArgs,
    },
    /// Exchange newline-delimited UTF-8 JSON over stdin and stdout.
    Control {
        name: String,
        #[arg(long, required = true)]
        stdio: bool,
        /// Bind the requests to a specific instance of the named session.
        #[arg(long, value_name = "ID")]
        session_id: Option<String>,
    },
}

#[derive(Args)]
struct LaunchArgs {
    /// Working directory for the new pane.
    #[arg(long, value_name = "DIR")]
    cwd: Option<String>,
    /// Program and arguments to run in the new pane.
    #[arg(last = true, value_name = "PROGRAM")]
    argv: Vec<String>,
}

pub(super) fn run(verb: &str, args: impl Iterator<Item = String>) -> Result<()> {
    let args = ["laztty session".to_owned(), verb.to_owned()]
        .into_iter()
        .chain(args);
    match Cli::try_parse_from(args) {
        Ok(cli) => cli.command.run(),
        Err(error) if error.kind() == ErrorKind::DisplayHelp => {
            attach_cli(STD_OUTPUT_HANDLE);
            print!("{error}");
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

impl Command {
    fn run(self) -> Result<()> {
        match self {
            Self::Panes { name } => run_request(name, Control::Panes {}),
            Self::Split {
                name,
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
                    Direction::Up
                } else {
                    Direction::Down
                };
                run_request(
                    name,
                    Control::Split {
                        pane_id,
                        direction,
                        cwd: absolute_cwd(launch.cwd)?,
                        argv: launch.argv,
                    },
                )
            }
            Self::NewTab { name, launch } => run_request(
                name,
                Control::NewTab {
                    cwd: absolute_cwd(launch.cwd)?,
                    argv: launch.argv,
                },
            ),
            Self::Control {
                name, session_id, ..
            } => run_stdio(name, session_id),
        }
    }
}

fn absolute_cwd(cwd: Option<String>) -> Result<Option<String>> {
    cwd.map(|cwd| {
        std::path::absolute(&cwd)
            .with_context(|| format!("invalid working directory {cwd:?}"))?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("working directory is not Unicode"))
    })
    .transpose()
}

fn run_request(name: String, operation: Control) -> Result<()> {
    ensure!(
        attach_cli(STD_OUTPUT_HANDLE),
        "standard output is unavailable"
    );
    let mut client = SessionClient::connect(Scope::Logon, false)
        .context("could not connect to the session server")?;
    let panes_requested = matches!(operation, Control::Panes {});
    let Reply::Controlled(reply) = client.request(control_request(name, None, operation))? else {
        bail!("unexpected session control response");
    };
    let mut output = io::stdout().lock();
    match reply {
        ControlReply::Panes { panes } if panes_requested => write_json(&mut output, &panes),
        ControlReply::Created { .. } if !panes_requested => write_json(&mut output, &reply),
        _ => bail!("unexpected session control response"),
    }
}

fn run_stdio(name: String, session_id: Option<String>) -> Result<()> {
    ensure!(
        attach_cli(STD_INPUT_HANDLE) && attach_cli(STD_OUTPUT_HANDLE),
        "session control --stdio requires standard input and output"
    );
    let mut client = SessionClient::connect(Scope::Logon, false)
        .context("could not connect to the session server")?;
    serve(io::stdin().lock(), io::stdout().lock(), |operation| {
        client
            .exchange(control_request(name.clone(), session_id.clone(), operation))
            .context("session control exchange failed")
    })
}

fn control_request(name: String, session_id: Option<String>, operation: Control) -> Request {
    Request::Control {
        name,
        session_id,
        operation,
    }
}

fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    mut request: impl FnMut(Control) -> Result<Reply>,
) -> Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let bytes = (&mut input)
            .take((MAX_REQUEST_BYTES + 1) as u64)
            .read_until(b'\n', &mut line)
            .context("could not read control request")?;
        if bytes == 0 {
            return Ok(());
        }
        let operation = if line.ends_with(b"\n") {
            serde_json::from_slice(&line).context("invalid control request")
        } else if bytes > MAX_REQUEST_BYTES {
            input
                .skip_until(b'\n')
                .context("could not discard oversized control request")?;
            Err(anyhow!("control request exceeds {MAX_REQUEST_BYTES} bytes"))
        } else {
            Err(anyhow!("control request ended before its newline"))
        };
        let reply = match operation {
            Ok(operation) => request(operation)?,
            Err(error) => Reply::Error(format!("{error:#}")),
        };
        match reply {
            Reply::Controlled(reply) => write_json(&mut output, &reply)?,
            Reply::Error(message) => {
                write_json(&mut output, &serde_json::json!({ "error": message }))?;
            }
            _ => bail!("unexpected session control response"),
        }
    }
}

fn write_json(output: &mut impl Write, reply: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *output, reply)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_requires_one_direction_and_preserves_child_arguments() {
        let base = ["laztty session", "split", "example", "--pane-id", "4"];
        for directions in [&[][..], &["--right", "--down"][..]] {
            assert!(
                Cli::try_parse_from(base.into_iter().chain(directions.iter().copied())).is_err()
            );
        }
        let argv = [r"C:\Program Files\child.exe", "--left", "日本語"];
        let cli =
            Cli::try_parse_from(base.into_iter().chain(["--right", "--"]).chain(argv)).unwrap();
        assert!(
            matches!(cli.command, Command::Split { pane_id: 4, right: true, launch, .. } if launch.argv == argv)
        );
    }

    #[test]
    fn stdio_recovers_after_invalid_utf8_oversized_and_rejected_requests() {
        let mut input = b"{\"op\":\"\xff\"}\n{\"op\":\"panes\"}\r\n".to_vec();
        input.resize(input.len() + MAX_REQUEST_BYTES + 1, b'x');
        input.extend_from_slice(
            b"\n{\"op\":\"panes\",\"cwd\":\".\"}\n{\"op\":\"panes\"}\n{\"op\":\"panes\"}",
        );
        let mut count = 0;
        let mut output = Vec::new();
        serve(input.as_slice(), &mut output, |operation| {
            assert!(matches!(operation, Control::Panes {}));
            count += 1;
            if count == 1 {
                return Ok(Reply::Error("session unavailable".into()));
            }
            Ok(Reply::Controlled(ControlReply::Panes { panes: Vec::new() }))
        })
        .unwrap();
        assert_eq!(count, 2);
        let replies: Vec<serde_json::Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 6);
        assert!(
            replies[0]["error"]
                .as_str()
                .unwrap()
                .starts_with("invalid control request")
        );
        assert_eq!(
            replies[1],
            serde_json::json!({"error":"session unavailable"})
        );
        assert_eq!(
            replies[2],
            serde_json::json!({"error":"control request exceeds 262144 bytes"})
        );
        assert!(
            replies[3]["error"]
                .as_str()
                .unwrap()
                .contains("unknown field")
        );
        assert_eq!(replies[4], serde_json::json!({"result":"panes","panes":[]}));
        assert_eq!(
            replies[5],
            serde_json::json!({"error":"control request ended before its newline"})
        );
    }

    #[test]
    fn stdio_stops_after_transport_failure() {
        let input = b"{\"op\":\"panes\"}\n{\"op\":\"panes\"}\n{\"op\":\"panes\"}\n";
        let mut count = 0;
        let mut output = Vec::new();
        let error = serve(input.as_slice(), &mut output, |operation| {
            assert!(matches!(operation, Control::Panes {}));
            count += 1;
            if count == 2 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "server disconnected",
                ))
                .context("session control exchange failed");
            }
            Ok(Reply::Controlled(ControlReply::Panes { panes: Vec::new() }))
        })
        .unwrap_err();
        assert_eq!(count, 2);
        assert_eq!(
            format!("{error:#}"),
            "session control exchange failed: server disconnected"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output).unwrap(),
            serde_json::json!({"result":"panes","panes":[]})
        );
    }
}
