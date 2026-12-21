use super::Target;
use crate::{
    attach_cli,
    session_wire::{Control, ControlReply, Reply, Request},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::Args;
use laztty_session::Direction;
use serde::Serialize;
use std::io::{self, BufRead, Read, Write};
use windows_sys::Win32::System::Console::{STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

const MAX_REQUEST_BYTES: usize = 256 * 1024;

#[derive(Args)]
pub(super) struct LaunchArgs {
    /// Working directory for the new pane, resolved on the host when using --via-ssh.
    #[arg(long, value_name = "DIR")]
    pub(super) cwd: Option<String>,
    /// Program and arguments to run in the new pane.
    #[arg(last = true, value_name = "PROGRAM")]
    pub(super) argv: Vec<String>,
}

pub(super) fn panes(target: Target, name: String) -> Result<()> {
    run_request(target, name, Control::Panes {})
}

pub(super) fn split(
    target: Target,
    name: String,
    pane_id: u64,
    direction: Direction,
    launch: LaunchArgs,
) -> Result<()> {
    let cwd = launch_cwd(&target, launch.cwd)?;
    run_request(
        target,
        name,
        Control::Split {
            pane_id,
            direction,
            cwd,
            argv: launch.argv,
        },
    )
}

pub(super) fn new_tab(target: Target, name: String, launch: LaunchArgs) -> Result<()> {
    let cwd = launch_cwd(&target, launch.cwd)?;
    run_request(
        target,
        name,
        Control::NewTab {
            cwd,
            argv: launch.argv,
        },
    )
}

fn launch_cwd(target: &Target, cwd: Option<String>) -> Result<Option<String>> {
    if matches!(target, Target::Ssh(_)) {
        // The remote server resolves relative paths from the session/pane directory.
        return Ok(cwd);
    }
    cwd.map(|cwd| {
        std::path::absolute(&cwd)
            .with_context(|| format!("invalid working directory {cwd:?}"))?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("working directory is not Unicode"))
    })
    .transpose()
}

fn run_request(target: Target, name: String, operation: Control) -> Result<()> {
    ensure!(
        attach_cli(STD_OUTPUT_HANDLE),
        "standard output is unavailable"
    );
    let mut client = connect(target)?;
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

pub(super) fn run_stdio(target: Target, name: String, session_id: Option<String>) -> Result<()> {
    ensure!(
        attach_cli(STD_INPUT_HANDLE) && attach_cli(STD_OUTPUT_HANDLE),
        "session control --stdio requires standard input and output"
    );
    let mut client = connect(target)?;
    serve(io::stdin().lock(), io::stdout().lock(), |operation| {
        client
            .exchange(control_request(name.clone(), session_id.clone(), operation))
            .context("session control exchange failed")
    })
}

fn connect(target: Target) -> Result<crate::session_client::SessionClient> {
    // Limit the SSH timeout to startup, not host commands or stdio lifetime.
    target
        .with_connection(false, Ok)
        .context("could not connect to the session server")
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
    fn remote_cwd_is_interpreted_on_the_host() {
        let path = r"relative with spaces\子";
        let remote = Target::Ssh("lab".parse().unwrap());
        assert_eq!(
            launch_cwd(&remote, Some(path.into())).unwrap().as_deref(),
            Some(path)
        );
        assert_eq!(launch_cwd(&remote, None).unwrap(), None);
        for scope in [
            crate::session_pipe::Scope::Logon,
            crate::session_pipe::Scope::SshShare,
        ] {
            let actual = launch_cwd(&Target::Local(scope), Some(path.into()))
                .unwrap()
                .unwrap();
            assert_eq!(
                std::path::Path::new(&actual),
                std::path::absolute(path).unwrap()
            );
        }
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
