//! A framed session connection carried by OpenSSH standard I/O.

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
        if self.stderr.lock().unwrap().is_empty() {
            // SSH can close stdout immediately after printing a diagnostic.
            // Give its stderr reader time to publish that message.
            let _ = self
                .stderr_done
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(100));
        }
        let stderr = self.stderr.lock().unwrap();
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
        let child = self.child.lock().unwrap().take();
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SshDestination(String);

impl SshDestination {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for SshDestination {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if !value.is_empty()
            && !value.starts_with('-')
            && !value.contains(|c: char| c.is_whitespace() || c.is_control())
        {
            Ok(Self(value.to_owned()))
        } else {
            Err("expected an OpenSSH destination or host alias".into())
        }
    }
}

fn ssh_command(host: &SshDestination) -> Command {
    let mut command = Command::new("ssh.exe");
    command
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
    let slot = process.stderr.clone();
    thread::Builder::new()
        .name("session SSH diagnostics".into())
        .spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(size @ 1..) = input.read(&mut buffer) {
                let mut stderr = slot.lock().unwrap();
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
                SessionClient::from_stream(reader, writer, move || cancel.cancel(), None)
                    .and_then(prepare)
                    .map_err(|error| detail.diagnose(error));
            let _ = done.send(connected);
        })?;
    match result.recv_timeout(STARTUP_TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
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
    let Request::Hello {
        version,
        large_views,
        binary_wire,
        ..
    } = request
    else {
        return wire::write(
            &mut output,
            &Reply::Error("session handshake required".into()),
        );
    };
    if version != wire::VERSION {
        return wire::write(
            &mut output,
            &Reply::Error(format!(
                "incompatible SSH session protocol version {version} (expected {})",
                wire::VERSION
            )),
        );
    }
    let mut pipe = match session_pipe::connect(Scope::SshShare, false) {
        Ok(pipe) => pipe,
        Err(error) => return wire::write(&mut output, &Reply::Error(format!("{error:#}"))),
    };
    let build = session_pipe::build_id()?;
    wire::write(
        &mut pipe,
        &Request::BridgeHello {
            version,
            build: build.clone(),
            large_views,
            binary_wire,
        },
    )?;
    let reply = wire::read::<Reply>(&mut pipe)?;
    let success = matches!(&reply, Reply::Hello { version, build: actual, .. } if *version == wire::VERSION && *actual == build);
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
}
