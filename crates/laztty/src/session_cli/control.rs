use super::{RemoteTargetArgs, Target};
use crate::{
    attach_cli,
    session_pipe::Scope,
    session_wire::{Control, ControlReply, Reply, Request},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::Args;
use laztty_session::{Direction, SshHost};
use serde::Serialize;
use std::io::{self, BufRead, Read, Write};
use windows_sys::Win32::System::Console::{STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

const MAX_REQUEST_BYTES: usize = 256 * 1024;

/// The same target syntax for every single-request and JSONL control command.
#[derive(Args)]
pub(super) struct ControlTarget {
    /// Session name. Omit inside a laztty pane to use its current session.
    name: Option<String>,
    #[command(flatten)]
    remote: RemoteTargetArgs,
    /// Bind requests to a particular session instance.
    #[arg(long, value_name = "ID")]
    session_id: Option<String>,
}

pub(super) struct Resolved {
    pub(super) target: Target,
    name: String,
    session_id: Option<String>,
    pane_id: Option<u64>,
}

impl ControlTarget {
    pub(super) fn resolve(self) -> Result<Resolved> {
        self.resolve_with(|key| std::env::var(key).ok())
    }

    pub(super) fn resolve_with(self, env: impl Fn(&str) -> Option<String>) -> Result<Resolved> {
        if let Some(name) = self.name {
            ensure!(!name.is_empty(), "session name must not be empty");
            return Ok(Resolved {
                target: self.remote.into_target(),
                name,
                session_id: self.session_id,
                pane_id: None,
            });
        }
        ensure!(
            self.remote.via_ssh.is_none() && !self.remote.ssh_share,
            "specify a session name with an explicit connection target"
        );
        let required = |key| {
            env(key)
                .filter(|value| !value.is_empty())
                .with_context(|| format!("specify a session name: missing {key}"))
        };
        let name = required("LAZTTY_SESSION")?;
        let session_id = required("LAZTTY_SESSION_ID")?;
        ensure!(
            self.session_id.as_ref().is_none_or(|id| *id == session_id),
            "specified session instance does not match the current pane"
        );
        let pane_id = required("LAZTTY_PANE_ID")?
            .parse()
            .context("invalid LAZTTY_PANE_ID")?;
        let scope = Scope::from_environment_name(&required("LAZTTY_SESSION_SCOPE")?)
            .context("invalid LAZTTY_SESSION_SCOPE")?;
        Ok(Resolved {
            target: Target::Local(scope),
            name,
            session_id: Some(session_id),
            pane_id: Some(pane_id),
        })
    }
}

#[derive(Args)]
#[group(id = "direction", required = true, multiple = false)]
pub(super) struct DirectionArgs {
    #[arg(long)]
    left: bool,
    #[arg(long)]
    right: bool,
    #[arg(long)]
    up: bool,
    #[arg(long)]
    down: bool,
}

impl DirectionArgs {
    pub(super) fn into_direction(self) -> Direction {
        if self.left {
            Direction::Left
        } else if self.right {
            Direction::Right
        } else if self.up {
            Direction::Above
        } else {
            debug_assert!(self.down);
            Direction::Below
        }
    }
}

#[derive(Args)]
pub(super) struct LaunchArgs {
    /// Working directory for the new pane, resolved on the host when using --via-ssh.
    #[arg(long, value_name = "DIR")]
    pub(super) cwd: Option<String>,
    /// Program and arguments to run in the new pane.
    #[arg(last = true, value_name = "PROGRAM")]
    pub(super) argv: Vec<String>,
}

#[derive(Args)]
pub(super) struct PaneTarget {
    #[command(flatten)]
    target: ControlTarget,
    #[arg(long, value_name = "ID")]
    pane_id: Option<u64>,
}

impl PaneTarget {
    pub(super) fn request(self, operation: impl FnOnce(u64) -> Control) -> Result<()> {
        let target = self.target.resolve()?;
        let pane = target.pane(self.pane_id)?;
        target.request(operation(pane))
    }
}

impl Resolved {
    pub(super) fn pane(&self, explicit: Option<u64>) -> Result<u64> {
        explicit
            .or(self.pane_id)
            .context("specify --pane-id when targeting a named session")
    }

    pub(super) fn split(
        self,
        pane_id: Option<u64>,
        direction: Direction,
        select: bool,
        launch: LaunchArgs,
    ) -> Result<()> {
        let pane_id = self.pane(pane_id)?;
        let cwd = launch_cwd(&self.target, launch.cwd)?;
        self.request(Control::Split {
            pane_id,
            direction,
            select,
            cwd,
            argv: launch.argv,
        })
    }

    pub(super) fn new_tab(
        self,
        pane_id: Option<u64>,
        select: bool,
        ssh_host: Option<SshHost>,
        launch: LaunchArgs,
    ) -> Result<()> {
        let source_pane = pane_id.or(self.pane_id);
        let cwd = launch_cwd(&self.target, launch.cwd)?;
        self.request(Control::NewTab {
            source_pane,
            select,
            ssh_host,
            cwd,
            argv: launch.argv,
        })
    }

    pub(super) fn request(self, operation: Control) -> Result<()> {
        ensure!(
            attach_cli(STD_OUTPUT_HANDLE),
            "standard output is unavailable"
        );
        let mut client = connect(self.target)?;
        let Reply::Controlled(reply) = checked_reply(operation, |operation| {
            client.request(control_request(self.name, self.session_id, operation))
        })?
        else {
            bail!("unexpected session control response");
        };
        let mut output = io::stdout().lock();
        match reply {
            ControlReply::Panes { panes } => write_json(&mut output, &panes),
            _ => write_json(&mut output, &reply),
        }
    }

    pub(super) fn stdio(self) -> Result<()> {
        ensure!(
            attach_cli(STD_INPUT_HANDLE) && attach_cli(STD_OUTPUT_HANDLE),
            "session control --stdio requires standard input and output"
        );
        let mut client = connect(self.target)?;
        serve(io::stdin().lock(), io::stdout().lock(), |operation| {
            client
                .exchange(control_request(
                    self.name.clone(),
                    self.session_id.clone(),
                    operation,
                ))
                .context("session control exchange failed")
        })
    }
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

fn checked_reply(
    operation: Control,
    request: impl FnOnce(Control) -> Result<Reply>,
) -> Result<Reply> {
    let valid: fn(&ControlReply) -> bool = match &operation {
        Control::Panes {} => |reply: &ControlReply| matches!(reply, ControlReply::Panes { .. }),
        Control::Split { .. } | Control::NewTab { .. } => {
            |reply: &ControlReply| matches!(reply, ControlReply::Created { .. })
        }
        Control::Focus { .. } => {
            |reply: &ControlReply| matches!(reply, ControlReply::Focused { .. })
        }
        Control::Resize { .. } => {
            |reply: &ControlReply| matches!(reply, ControlReply::Resized { .. })
        }
        Control::ActivateTab { .. } | Control::ActivateTabRelative { .. } => {
            |reply| matches!(reply, ControlReply::Activated { .. })
        }
        Control::ClosePane { .. } | Control::CloseTab { .. } => {
            |reply| matches!(reply, ControlReply::Closed { .. })
        }
        Control::ClearScrollback { .. } => |reply| matches!(reply, ControlReply::Cleared {}),
        Control::SendText { .. } => |reply| matches!(reply, ControlReply::Sent {}),
        Control::GetText { .. } => |reply| matches!(reply, ControlReply::Text { .. }),
    };
    let reply = request(operation)?;
    ensure!(
        matches!(&reply, Reply::Error(_))
            || matches!(&reply, Reply::Controlled(value) if valid(value)),
        "unexpected session control response"
    );
    Ok(reply)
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
        let operation = if bytes > MAX_REQUEST_BYTES {
            if !line.ends_with(b"\n") {
                input
                    .skip_until(b'\n')
                    .context("could not discard oversized control request")?;
            }
            Err(anyhow!("control request exceeds {MAX_REQUEST_BYTES} bytes"))
        } else if line.ends_with(b"\n") {
            serde_json::from_slice(&line).context("invalid control request")
        } else {
            Err(anyhow!("control request ended before its newline"))
        };
        let reply = match operation {
            Ok(operation) => checked_reply(operation, &mut request)?,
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

    fn current(key: &str) -> Option<String> {
        Some(
            match key {
                "LAZTTY_SESSION" => "here",
                "LAZTTY_SESSION_ID" => "instance-9",
                "LAZTTY_PANE_ID" => "17",
                "LAZTTY_SESSION_SCOPE" => "ssh-share",
                _ => return None,
            }
            .into(),
        )
    }

    fn implicit() -> ControlTarget {
        ControlTarget {
            name: None,
            remote: RemoteTargetArgs::default(),
            session_id: None,
        }
    }

    #[test]
    fn current_target_uses_all_identity_fields_and_no_guessed_scope() {
        for (scope, expected) in [("logon", Scope::Logon), ("ssh-share", Scope::SshShare)] {
            let result = implicit()
                .resolve_with(|key| {
                    if key == "LAZTTY_SESSION_SCOPE" {
                        Some(scope.into())
                    } else {
                        current(key)
                    }
                })
                .unwrap();
            assert_eq!(result.target, Target::Local(expected));
            assert_eq!(result.name, "here");
            assert_eq!(result.session_id.as_deref(), Some("instance-9"));
            assert_eq!(result.pane(None).unwrap(), 17);
            assert_eq!(result.pane(Some(23)).unwrap(), 23);
        }
        for missing in [
            "LAZTTY_SESSION",
            "LAZTTY_SESSION_ID",
            "LAZTTY_PANE_ID",
            "LAZTTY_SESSION_SCOPE",
        ] {
            assert!(
                implicit()
                    .resolve_with(|key| (key != missing).then(|| current(key)).flatten())
                    .is_err()
            );
            assert!(
                implicit()
                    .resolve_with(|key| if key == missing {
                        Some(String::new())
                    } else {
                        current(key)
                    })
                    .is_err()
            );
        }
        for (key, invalid) in [
            ("LAZTTY_PANE_ID", "-1"),
            ("LAZTTY_PANE_ID", "18446744073709551616"),
            ("LAZTTY_SESSION_SCOPE", "other"),
        ] {
            assert!(
                implicit()
                    .resolve_with(|name| if name == key {
                        Some(invalid.into())
                    } else {
                        current(name)
                    })
                    .is_err()
            );
        }
        let mut args = implicit();
        args.session_id = Some("stale".into());
        assert!(args.resolve_with(current).is_err());
        let mut args = implicit();
        args.remote.ssh_share = true;
        assert!(args.resolve_with(current).is_err());
        let mut args = implicit();
        args.remote.via_ssh = Some("lab".parse().unwrap());
        assert!(args.resolve_with(current).is_err());
    }

    #[test]
    fn explicitly_named_targets_do_not_inherit_an_unrelated_pane_context() {
        let mut args = implicit();
        args.name = Some("other".into());
        args.session_id = Some("its-instance".into());
        let result = args.resolve_with(current).unwrap();
        assert_eq!(result.target, Target::Local(Scope::Logon));
        assert_eq!(result.name, "other");
        assert_eq!(result.session_id.as_deref(), Some("its-instance"));
        assert!(result.pane(None).is_err());
        assert_eq!(result.pane(Some(11)).unwrap(), 11);
        let mut empty = implicit();
        empty.name = Some(String::new());
        assert!(empty.resolve_with(current).is_err());
    }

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
    fn stdio_enforces_inclusive_line_limit_and_preserves_the_next_request() {
        let json = b"{\"op\":\"panes\"}";
        let mut input = Vec::new();
        for length in [
            MAX_REQUEST_BYTES,
            MAX_REQUEST_BYTES + 1,
            MAX_REQUEST_BYTES + 2,
        ] {
            input.extend_from_slice(json);
            input.resize(input.len() + length - json.len() - 1, b' ');
            input.push(b'\n');
        }
        input.extend_from_slice(json);
        input.push(b'\n');
        let mut output = Vec::new();
        let mut count = 0;
        serve(input.as_slice(), &mut output, |op| {
            assert!(matches!(op, Control::Panes {}));
            count += 1;
            Ok(Reply::Controlled(ControlReply::Panes { panes: Vec::new() }))
        })
        .unwrap();
        let lines = String::from_utf8(output).unwrap();
        let results = lines
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(count, 2);
        assert_eq!(results.len(), 4);
        assert_eq!(results[0]["result"], "panes");
        assert_eq!(results[1]["error"], "control request exceeds 262144 bytes");
        assert_eq!(results[2]["error"], "control request exceeds 262144 bytes");
        assert_eq!(results[3]["result"], "panes");
    }

    #[test]
    fn unexpected_responses_are_rejected_before_output() {
        let mut output = Vec::new();
        for reply in [
            Reply::Controlled(ControlReply::Focused { moved: true }),
            Reply::Ok,
        ] {
            let mut reply = Some(reply);
            let err = serve(b"{\"op\":\"panes\"}\n".as_slice(), &mut output, |_| {
                Ok(reply.take().unwrap())
            })
            .unwrap_err();
            assert_eq!(err.to_string(), "unexpected session control response");
            assert!(output.is_empty());
        }
        let reply = checked_reply(Control::Panes {}, |_| {
            Ok(Reply::Controlled(ControlReply::Resized { resized: true }))
        });
        assert!(reply.is_err());
    }

    #[test]
    fn escaped_text_is_bounded_by_encoded_json_line_not_only_decoded_bytes() {
        let encoded = |text: String| {
            let mut data = serde_json::to_vec(&Control::SendText { pane_id: 17, text }).unwrap();
            data.push(b'\n');
            data
        };
        let fitting = "\0".repeat((MAX_REQUEST_BYTES - encoded(String::new()).len()) / 6);
        let too_large = fitting.clone() + "\0";
        let mut input = encoded(fitting.clone());
        assert!(input.len() <= MAX_REQUEST_BYTES);
        let rejected = encoded(too_large);
        assert!(rejected.len() > MAX_REQUEST_BYTES);
        input.extend_from_slice(&rejected);
        input.extend_from_slice(b"{\"op\":\"panes\"}\n");
        let mut output = Vec::new();
        let mut count = 0;
        serve(input.as_slice(), &mut output, |operation| {
            count += 1;
            match operation {
                Control::SendText { pane_id, text } => {
                    assert_eq!(pane_id, 17);
                    assert_eq!(text, fitting);
                    Ok(Reply::Controlled(ControlReply::Sent {}))
                }
                Control::Panes {} => {
                    Ok(Reply::Controlled(ControlReply::Panes { panes: Vec::new() }))
                }
                _ => panic!("unexpected operation"),
            }
        })
        .unwrap();
        assert_eq!(count, 2);
        let lines = String::from_utf8(output).unwrap();
        let replies = lines
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["result"], "sent");
        assert_eq!(replies[1]["error"], "control request exceeds 262144 bytes");
        assert_eq!(replies[2]["result"], "panes");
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
