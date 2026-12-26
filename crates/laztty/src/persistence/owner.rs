//! Persistent owner identity. A missing pipe alone never releases a workspace.
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::{
    process::{ObservedProcess, ProcessState},
    security::win_error,
};
use serde::{Deserialize, Serialize};
use std::process;
use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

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
        let handle = ObservedProcess::open(pid).context("open current workspace owner")?;
        let owner = Self {
            build: build.into(),
            instance: instance.into(),
            endpoint: endpoint.into(),
            pid,
            created: handle.creation_time()?,
            restoring: None,
        };
        owner.validate()?;
        Ok(owner)
    }

    #[cfg(feature = "server")]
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
        prior: Option<&super::Workspace>,
    ) -> Result<()> {
        let handoff_interrupted = prior.is_some_and(|prev| {
            self.build == prev.build_id
                && prev.last_run_epoch.checked_add(1) == Some(state.last_run_epoch)
                && state.shutdown_state == super::ShutdownState::Running
        });
        ensure!(
            self.build == state.build_id || handoff_interrupted,
            "inconsistent workspace owner"
        );
        if self.build == state.build_id
            && let Some(start) = self.restoring.take()
        {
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
        let handle = match ObservedProcess::open(self.pid) {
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
        if handle.creation_time().with_context(|| self.description())? != self.created {
            return Ok(());
        }
        match handle.poll() {
            ProcessState::Exited => Ok(()),
            ProcessState::Running => {
                anyhow::bail!("workspace owner still running: {}", self.description())
            }
            ProcessState::Failed(error) => Err(error).with_context(|| self.description()),
            ProcessState::Unexpected(status) => anyhow::bail!(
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
            created: ObservedProcess::open(child.id())
                .unwrap()
                .creation_time()
                .unwrap(),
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
