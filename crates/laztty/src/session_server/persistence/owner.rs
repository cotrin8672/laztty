//! Persistent owner identity. A missing pipe alone never releases a workspace.
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::security::{checked, win_error};
use serde::{Deserialize, Serialize};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, FILETIME, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    },
};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub build: String,
    pub instance: String,
    pub endpoint: String,
    pub(crate) pid: u32,
    created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restoring: Option<RestoreStart>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreStart {
    id: String,
    generation: u64,
    epoch: u64,
}

impl Owner {
    pub(crate) fn current(build: &str, instance: &str, endpoint: &str) -> Result<Self> {
        let pid = process::id();
        let handle = open(pid).context("open current workspace owner")?;
        let owner = Self {
            build: build.into(),
            instance: instance.into(),
            endpoint: endpoint.into(),
            pid,
            created: creation_time(&handle)?,
            restoring: None,
        };
        owner.validate()?;
        Ok(owner)
    }

    pub(super) fn restoring(&self, state: &super::Workspace) -> Self {
        Self {
            restoring: Some(RestoreStart {
                id: state.workspace_id.clone(),
                generation: state.saved_generation,
                epoch: state.last_run_epoch,
            }),
            ..self.clone()
        }
    }

    // Each restore alone advances both counters by one, even when updating
    // owner.json then fails. Session::save_initial advances only generation
    // before publication; the marker can never match a published session.
    pub(super) fn ensure_recoverable(
        mut self,
        current: &Self,
        state: &super::Workspace,
    ) -> Result<()> {
        ensure!(self.build == state.build_id, "inconsistent workspace owner");
        if let Some(start) = self.restoring.take() {
            ensure!(
                start.id == state.workspace_id
                    && (1..=state.last_run_epoch).contains(&start.epoch)
                    && (1..=state.saved_generation).contains(&start.generation),
                "inconsistent workspace restore marker"
            );
            let attempts = state.last_run_epoch - start.epoch;
            let saves = state.saved_generation - start.generation;
            ensure!(attempts <= saves, "inconsistent workspace restore counters");
            if &self == current
                && attempts == saves
                && state.shutdown_state == super::ShutdownState::Running
            {
                return Ok(());
            }
        }
        self.ensure_exited()
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.pid != 0
                && self.created != 0
                && [&self.build, &self.instance, &self.endpoint]
                    .iter()
                    .all(|value| !value.is_empty() && !value.contains(char::is_control)),
            "invalid workspace owner metadata"
        );
        Ok(())
    }

    pub(crate) fn ensure_exited(&self) -> Result<()> {
        self.validate()?;
        let handle = match open(self.pid) {
            Ok(handle) => handle,
            // PID zero was rejected above. With fixed valid access flags this
            // is the missing PID case. Do not treat access denied as absence.
            Err(error) if win_error(&error, ERROR_INVALID_PARAMETER) => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot inspect {}", self.description()));
            }
        };
        // Read the time and wait on the same object, even if the PID is reused.
        if creation_time(&handle).with_context(|| self.description())? != self.created {
            return Ok(());
        }
        // SAFETY: The owned process handle has SYNCHRONIZE rights and stays open for the wait.
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => anyhow::bail!("workspace owner still running: {}", self.description()),
            WAIT_FAILED => Err(io::Error::last_os_error()).with_context(|| self.description()),
            status => anyhow::bail!(
                "unexpected process wait status {status} for {}",
                self.description()
            ),
        }
    }

    pub(super) fn description(&self) -> String {
        format!(
            "PID={} created(FILETIME)={} build={} instance={} endpoint={}",
            self.pid, self.created, self.build, self.instance, self.endpoint
        )
        .replace(char::is_control, "�")
    }
}

fn open(pid: u32) -> io::Result<OwnedHandle> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: All arguments are values and a null return is checked before adoption.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned a valid handle with unique ownership.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn creation_time(handle: &OwnedHandle) -> io::Result<u64> {
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: The handle has query rights and the four output buffers are distinct and writable.
    checked(unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    })?;
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    #[test]
    fn reused_pid_is_distinct_from_an_unverifiable_owner() {
        let mut owner = Owner::current("old-build", "other-login", "missing-pipe").unwrap();
        let error = owner.ensure_exited().unwrap_err().to_string();
        for part in [
            "old-build",
            "other-login",
            "missing-pipe",
            &process::id().to_string(),
            &owner.created.to_string(),
        ] {
            assert!(error.contains(part));
        }
        owner.created -= 1;
        owner.ensure_exited().unwrap();
        owner.created = 0;
        assert!(owner.ensure_exited().is_err());
        owner.created = 1;
        owner.pid = 0;
        assert!(owner.ensure_exited().is_err());
    }

    #[test]
    fn saved_owner_blocks_until_its_process_exits() {
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/q"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let owner = Owner {
            pid: child.id(),
            created: creation_time(&open(child.id()).unwrap()).unwrap(),
            ..Owner::current("build", "instance", "endpoint").unwrap()
        };
        let saved: Owner = serde_json::from_slice(&serde_json::to_vec(&owner).unwrap()).unwrap();
        assert!(saved.ensure_exited().is_err());
        child.kill().unwrap();
        child.wait().unwrap();
        saved.ensure_exited().unwrap();
        drop(child);
        saved.ensure_exited().unwrap();
    }
}
