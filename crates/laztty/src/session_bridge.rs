//! A framed session connection carried by OpenSSH standard I/O.
use crate::lock_or_recover;
use laztty_session::{SSH_EXECUTABLE, SshDestination};

use crate::{
    session_client::SessionClient,
    session_pipe::{self, Pipe, Scope},
    session_wire::{self as wire, Reply, Request},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::{io::BorrowedHandle, process::CommandExt},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::{
        Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        Threading::CREATE_NO_WINDOW,
    },
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);

struct Process {
    child: Mutex<Option<Child>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_done: Mutex<mpsc::Receiver<()>>,
}

impl Process {
    fn diagnose(&self, error: anyhow::Error) -> anyhow::Error {
        if lock_or_recover(&self.stderr).is_empty() {
            // SSH can close stdout immediately after printing a diagnostic.
            // Give its stderr reader time to publish that message.
            let _ = lock_or_recover(&self.stderr_done).recv_timeout(Duration::from_millis(100));
        }
        let stderr = lock_or_recover(&self.stderr);
        let text: String = String::from_utf8_lossy(&stderr)
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
            .collect();
        let text = text.trim();
        if text.is_empty() {
            error.context("SSH session transport")
        } else {
            error.context(format!("SSH session transport: {text}"))
        }
    }

    fn cancel(&self) {
        let child = lock_or_recover(&self.child).take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn ssh_command(host: &SshDestination) -> Command {
    let mut command = Command::new(SSH_EXECUTABLE);
    command
        .env_remove(laztty_terminal_api::RESUME_TOKEN_ENV)
        .args([
            "-T",
            "-a",
            "-x",
            "-e",
            "none",
            "-S",
            "none",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "NoHostAuthenticationForLocalhost=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "--",
        ])
        .arg(host.as_str())
        .arg("cmd.exe /d /c laztty.exe __session-bridge")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

pub(crate) fn with_connection<T: Send + 'static>(
    host: &SshDestination,
    prepare: impl FnOnce(SessionClient) -> Result<T> + Send + 'static,
) -> Result<T> {
    connect(host, Default::default(), prepare)
}

type Stop = Box<dyn FnOnce() + Send>;

#[derive(Clone, Default)]
pub(crate) struct Attempt(Arc<Mutex<(bool, Vec<Stop>)>>);
impl Attempt {
    pub fn cancel(&self) {
        let mut state = lock_or_recover(&self.0);
        state.0 = true;
        let stops = std::mem::take(&mut state.1);
        drop(state);
        for stop in stops {
            stop()
        }
    }
    pub fn register(&self, stop: impl FnOnce() + Send + 'static) {
        let mut state = lock_or_recover(&self.0);
        if state.0 {
            drop(state);
            stop()
        } else {
            state.1.push(Box::new(stop));
        }
    }
}

pub(crate) fn connect<T: Send + 'static>(
    host: &SshDestination,
    attempt: Attempt,
    prepare: impl FnOnce(SessionClient) -> Result<T> + Send + 'static,
) -> Result<T> {
    let build = session_pipe::build_id()?;
    let mut child = ssh_command(host)
        .spawn()
        .context("start the OpenSSH client (ssh.exe)")?;
    let reader = child.stdout.take().unwrap();
    let writer = child.stdin.take().unwrap();
    let mut input = child.stderr.take().unwrap();
    let (finished, stderr_done) = mpsc::channel();
    let process = Arc::new(Process {
        child: Mutex::new(Some(child)),
        stderr: Arc::default(),
        stderr_done: Mutex::new(stderr_done),
    });
    let pending = process.clone();
    attempt.register(move || pending.cancel());
    let slot = process.stderr.clone();
    thread::Builder::new()
        .name("session SSH diagnostics".into())
        .spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(size @ 1..) = input.read(&mut buffer) {
                let mut stderr = lock_or_recover(&slot);
                // Drain the channel continuously while remembering the last 8 KiB.
                let discard = (stderr.len() + size).saturating_sub(8192);
                stderr.drain(..discard);
                stderr.extend_from_slice(&buffer[..size]);
            }
            let _ = finished.send(());
        })?;
    let detail = process.clone();
    let cancel = process.clone();
    let (done, result) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("session SSH startup".into())
        .spawn(move || {
            let connected =
                SessionClient::from_stream(reader, writer, move || cancel.cancel(), &build)
                    .and_then(prepare)
                    .map_err(|error| detail.diagnose(error));
            let _ = done.send(connected);
        })?;
    match result.recv_timeout(STARTUP_TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            attempt.cancel();
            process.cancel();
            bail!("timed out preparing the SSH session")
        }
        Err(error) => Err(error).context("prepare the SSH session"),
    }
}

pub(crate) fn run() -> Result<()> {
    let mut input = standard_file(STD_INPUT_HANDLE)?;
    let mut output = standard_file(STD_OUTPUT_HANDLE)?;
    let request = wire::read(&mut input)?;
    let Request::Hello { version, build } = request else {
        return wire::write(
            &mut output,
            &Reply::Error("session handshake required".into()),
        );
    };
    let expected = session_pipe::build_id()?;
    if let Err(error) = wire::check_protocol(version, &build, &expected) {
        return wire::write(&mut output, &Reply::Error(error.to_string()));
    }
    let mut pipe = match session_pipe::connect(Scope::SshShare, false) {
        Ok(pipe) => pipe,
        Err(error) => return wire::write(&mut output, &Reply::Error(format!("{error:#}"))),
    };
    wire::write(
        &mut pipe,
        &Request::BridgeHello {
            version,
            build: expected.clone(),
        },
    )?;
    let reply = wire::read::<Reply>(&mut pipe)?;
    let success = match &reply {
        Reply::Hello {
            version,
            build: actual,
            ..
        } => wire::check_protocol(*version, actual, &expected).is_ok(),
        _ => false,
    };
    wire::write(&mut output, &reply)?;
    if success {
        relay(input, output, pipe)?;
    }
    Ok(())
}

fn relay(mut input: File, mut output: File, pipe: Pipe) -> Result<()> {
    let (finished, end) = mpsc::channel();
    let sending = finished.clone();
    let mut writer = pipe.clone();
    thread::Builder::new()
        .name("session bridge input".into())
        .spawn(move || {
            let _ = sending.send(io::copy(&mut input, &mut writer));
        })?;
    let mut reader = pipe.clone();
    thread::Builder::new()
        .name("session bridge output".into())
        .spawn(move || {
            let _ = finished.send(io::copy(&mut reader, &mut output));
        })?;
    // Either direction can go away first. Cancelling the pipe releases the
    // counterpart waiting on IPC, and bridge process exit closes its stdio.
    let result = end.recv().context("wait for the SSH session bridge")?;
    pipe.cancel();
    match result {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error).context("relay the SSH session stream"),
    }
}

fn standard_file(stream: u32) -> Result<File> {
    // SAFETY: `GetStdHandle` takes a standard stream constant and returns a handle or sentinel checked below.
    let handle = unsafe { GetStdHandle(stream) };
    ensure!(
        !handle.is_null() && handle != INVALID_HANDLE_VALUE,
        "the SSH bridge requires redirected standard input and output"
    );
    // The inherited handles remain owned by the process. Copy the handle for
    // SAFETY: `handle` was verified non-null and not `INVALID_HANDLE_VALUE`, and stays valid for this function.
    let handle = unsafe { BorrowedHandle::borrow_raw(handle) };
    Ok(File::from(handle.try_clone_to_owned()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_invokes_the_fixed_remote_command_without_interactive_features() {
        let destination: SshDestination = "user@example".parse().unwrap();
        let command = ssh_command(&destination);
        assert!(
            command.get_envs().any(|(key, value)| {
                key.eq_ignore_ascii_case("OSC7577_TOKEN") && value.is_none()
            })
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            &args[args.len() - 3..],
            [
                "--",
                "user@example",
                "cmd.exe /d /c laztty.exe __session-bridge"
            ]
        );
        for expected in [
            "-T",
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ClearAllForwardings=yes",
        ] {
            assert!(args.iter().any(|arg| *arg == expected));
        }
        for invalid in ["", "-oProxyCommand=x", "x y", "x\n"] {
            assert!(invalid.parse::<SshDestination>().is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn cancelling_startup_stops_ssh_and_quic_even_when_registration_races() {
        let attempt = Attempt::default();
        let (tx, rx) = mpsc::channel();
        for id in 0..3 {
            if id == 2 {
                attempt.cancel();
            }
            let tx = tx.clone();
            attempt.register(move || tx.send(id).unwrap());
        }
        attempt.cancel();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [0, 1, 2]);
    }
}
