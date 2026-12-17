//! The shell hook can exchange the pending job without a PTY dependency.
use super::Pipe;
use anyhow::Result;
use laztty_win_ipc::process::ObservedProcess;
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, sync::mpsc, thread, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) struct Process {
    pub(crate) handle: ObservedProcess,
    pub(crate) created: u64,
    pub(crate) sid: String,
}

impl Process {
    pub(crate) fn open(pid: u32) -> io::Result<Self> {
        let handle = ObservedProcess::open(pid)?;
        let created = handle.creation_time()?;
        let sid = handle.query().token()?.user_sid()?;
        Ok(Self {
            handle,
            created,
            sid,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Job {
    pub(crate) argv: Vec<String>,
    pub(crate) image: PathBuf,
    pub(crate) cwd: PathBuf,
}

// Bound the handoff even if the peer is interrupted after reading the request.
// An ambiguous result is never retried by launching the application directly.
pub(crate) fn exchange<T>(
    mut pipe: Pipe,
    operation: impl FnOnce(&mut Pipe) -> Result<T>,
) -> Result<T> {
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
