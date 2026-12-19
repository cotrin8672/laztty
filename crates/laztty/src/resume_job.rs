//! A one-shot helper started by the ordinary interactive shell.
mod child;
#[cfg(test)]
mod tests;

use crate::{
    session_pipe::{
        self, Scope,
        handoff::{Job, Process, exchange},
    },
    session_wire as wire,
};
use anyhow::{Result, ensure};
use laztty_win_ipc::process::ProcessState;
use std::{os::windows::io::AsRawHandle, path::PathBuf};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

fn verified_server(pid: u32) -> std::io::Result<bool> {
    let first = Process::open(pid)?;
    let second = Process::open(pid)?;
    let image = PathBuf::from(second.handle.query().image_path()?);
    Ok(first.created == second.created
        && first.sid == second.sid
        && matches!(first.handle.poll(), ProcessState::Running)
        && matches!(second.handle.poll(), ProcessState::Running)
        && image.is_absolute()
        && image.to_str().is_some()
        && session_pipe::hook_peer(&image, session_pipe::Role::Server))
}

pub(crate) fn run(id: &str) -> Result<()> {
    let pipe = session_pipe::connect(Scope::Logon, false)?;
    let mut server = 0;
    // SAFETY: This is a live pipe client and server is a writable PID.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) };
    ensure!(
        ok != 0 && verified_server(server)?,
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
