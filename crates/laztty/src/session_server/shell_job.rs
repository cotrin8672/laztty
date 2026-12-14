//! Start a job inside its ordinary interactive shell. Only a short-lived
//! rendezvous ID enters the shell's source. The server keeps the arguments
//! until the writer has atomically consumed the approved record.
mod child;
#[cfg(test)]
mod tests;

use super::{
    Pipe, Scope,
    launch::{PreparedShell, StartedShell},
    resume, session_pipe, wire,
};
use anyhow::{Context, Result, ensure};
use laztty_core::lock_or_recover;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

const TIMEOUT: Duration = Duration::from_secs(20);
static PENDING: Mutex<BTreeMap<String, mpsc::Sender<Arrival>>> = Mutex::new(BTreeMap::new());

struct Arrival {
    peer: u32,
    path: Option<String>,
    pipe: Pipe,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    argv: Vec<String>,
    image: PathBuf,
    cwd: PathBuf,
}

pub(super) struct WaitingJob {
    pub(super) path: Option<String>,
    peer: resume::JobPeer,
    hook: resume::Hook,
    pipe: Pipe,
    shell: StartedShell,
}

pub(super) enum Shell {
    Pwsh,
    Nu,
}

pub(super) fn supported(command: &[String]) -> Option<Shell> {
    let (exe, args) = command.split_first()?;
    let name = Path::new(exe).file_name()?.to_str()?.to_ascii_lowercase();
    let accepts = |flags: &[&str]| {
        args.iter()
            .all(|arg| flags.iter().any(|flag| arg.eq_ignore_ascii_case(flag)))
    };
    // Both branches preserve startup files. Do not override user-provided
    // scripts, commands or unknown startup switches.
    match name.as_str() {
        "pwsh" | "pwsh.exe" if accepts(&["-NoLogo", "-NoProfile", "-NoExit", "-Login", "-l"]) => {
            Some(Shell::Pwsh)
        }
        "nu" | "nu.exe"
            if accepts(&[
                "-i",
                "--interactive",
                "-l",
                "--login",
                "-n",
                "--no-config-file",
                "--no-history",
            ]) =>
        {
            Some(Shell::Nu)
        }
        _ => None,
    }
}

fn hook(command: &[String], id: &str) -> Option<Vec<String>> {
    let shell = supported(command)?;
    let mut command = command.to_vec();
    match shell {
        Shell::Pwsh => {
            if !command[1..]
                .iter()
                .any(|arg| arg.eq_ignore_ascii_case("-NoExit"))
            {
                command.push("-NoExit".into());
            }
            command.push("-Command".into());
            // A native pipeline can kill its producer on Ctrl+C, leaving
            // the application alive behind a new PowerShell prompt. Wait on
            // the process itself. Only the generated hex ID reaches -Command.
            command.push(format!("[System.Diagnostics.Process]::Start($env:LAZTTY_EXE, '__resume-job {id}').WaitForExit()"));
        }
        Shell::Nu => {
            command.push("--execute".into());
            command.push(format!("^$env.LAZTTY_EXE __resume-job '{id}'"));
        }
    }
    Some(command)
}

struct PendingHook {
    id: String,
    receive: mpsc::Receiver<Arrival>,
}

impl PendingHook {
    fn register(id: String) -> Self {
        let (send, receive) = mpsc::channel();
        lock_or_recover(&PENDING).insert(id.clone(), send);
        Self { id, receive }
    }

    fn wait(
        self,
        active: impl Fn() -> bool,
        exited: impl Fn() -> bool,
        deadline: Instant,
    ) -> Result<Arrival> {
        loop {
            ensure!(active(), "shell preparation cancelled");
            ensure!(!exited(), "shell exited before the hook was ready");
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !left.is_zero(),
                "shell startup timed out; review the program again"
            );
            match self
                .receive
                .recv_timeout(left.min(Duration::from_millis(100)))
            {
                Ok(arrival) => return Ok(arrival),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("shell hook unavailable")
                }
            }
        }
    }
}

impl Drop for PendingHook {
    fn drop(&mut self) {
        lock_or_recover(&PENDING).remove(&self.id);
    }
}

pub(super) fn prepare(
    shell: &PreparedShell,
    cwd: &Path,
    active: impl Fn() -> bool,
) -> Result<Option<WaitingJob>> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).context("generate shell rendezvous")?;
    let id = data_encoding::HEXLOWER.encode(&bytes);
    let Some(command) = hook(shell.command(), &id) else {
        return Ok(None);
    };
    let pending = PendingHook::register(id);
    let hook = resume::Hook::default();
    let shell = shell.start_hook(command, cwd, hook.clone())?;
    let arrival = pending.wait(active, || shell.0.exited(), Instant::now() + TIMEOUT)?;
    let pid = shell.0.root_process_id().context("missing shell process")?;
    ensure!(!shell.0.exited(), "shell exited");
    let peer = resume::job_peer(Some(pid), arrival.peer).context("unexpected shell hook")?;
    Ok(Some(WaitingJob {
        peer,
        hook,
        path: arrival.path,
        pipe: arrival.pipe,
        shell,
    }))
}

pub(super) fn serve(pipe: &mut Pipe, peer: u32, id: String, path: Option<String>) -> Result<()> {
    let sender = lock_or_recover(&PENDING)
        .remove(&id)
        .context("expired shell hook")?;
    sender
        .send(Arrival {
            peer,
            path,
            pipe: pipe.clone(),
        })
        .map_err(|_| anyhow::anyhow!("expired shell hook"))
}

// Bound the handoff even if the peer is interrupted after reading the request.
// An ambiguous result is never retried by launching the application directly.
fn exchange<T>(mut pipe: Pipe, operation: impl FnOnce(&mut Pipe) -> Result<T>) -> Result<T> {
    let watchdog = pipe.clone();
    let (done, wait) = mpsc::channel::<()>();
    thread::Builder::new()
        .name("shell handoff timeout".into())
        .spawn(move || {
            if matches!(
                wait.recv_timeout(TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                watchdog.cancel();
            }
        })?;
    let result = operation(&mut pipe);
    drop(done);
    result
}

impl WaitingJob {
    pub(super) fn start(self, argv: Vec<String>, image: &Path) -> Result<StartedShell> {
        ensure!(!self.shell.0.exited(), "shell exited");
        let job = Job {
            argv,
            image: image.into(),
            cwd: self.shell.3.clone(),
        };
        // The application may report before the helper acknowledges the launch.
        ensure!(
            self.hook.set((self.peer, job.image.clone())).is_ok(),
            "shell hook already used"
        );
        exchange(self.pipe, |pipe| {
            wire::write(pipe, &job)?;
            ensure!(wire::read::<bool>(pipe)?, "job could not be started");
            Ok(())
        })?;
        Ok(self.shell)
    }
}

pub(crate) fn run(id: &str) -> Result<()> {
    let pipe = session_pipe::connect(Scope::Logon, false)?;
    let mut server = 0;
    // SAFETY: This is a live pipe client and server is a writable PID.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) };
    ensure!(
        ok != 0 && resume::job_peer(None, server).is_some(),
        "unexpected session server"
    );
    let child = exchange(pipe, |pipe| {
        wire::write(
            pipe,
            &wire::Request::ShellJob {
                id: id.into(),
                path: std::env::var("PATH").ok(),
            },
        )?;
        let job: Job = wire::read(pipe)?;
        let child = child::spawn(job);
        wire::write(pipe, &child.is_ok())?;
        child
    })?;
    child::wait(child)
}
