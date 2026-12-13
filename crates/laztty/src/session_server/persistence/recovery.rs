//! Discovery returns only durable identity and status. Always reacquire both
//! locks and recheck the binding for an action based on an earlier list.
use super::{Lease, ShutdownState, Store, Writer, acquire, disk, lock, read_owner};
use crate::session_wire::{RecoveryEntry, RecoveryTarget};
use anyhow::{Context, Result, ensure};
use data_encoding::HEXLOWER;
use laztty_session::ValidatedMux;
use laztty_win_ipc::security::verify_private_directory;
use std::{
    fs::{self, File},
    path::Path,
};

impl Store {
    pub(super) fn conflict(&self, state: &super::Workspace) -> anyhow::Error {
        let arg = crate::session_wire::command_name(&state.name);
        let action = if state.build_id == self.owner.build {
            "A saved workspace already exists. Please recover or discard it first. To recover, run"
        } else {
            "This workspace belongs to a different build. To recover, use the original laztty executable and run"
        };
        anyhow::anyhow!(
            "{action} `laztty session recover {arg}`. To permanently discard this workspace, run `laztty session recover {arg} --discard`."
        )
    }

    pub(crate) fn list_recoverable(&self) -> Result<Vec<RecoveryEntry>> {
        self.list(false)
    }

    pub(in crate::session_server) fn list_saved(&self) -> Result<Vec<RecoveryEntry>> {
        self.list(true)
    }

    fn list(&self, include_other_builds: bool) -> Result<Vec<RecoveryEntry>> {
        verify_private_directory(&self.root)?;
        let mut entries = Vec::new();
        for item in fs::read_dir(&self.root)? {
            let pointer = item?.path();
            let Some(hash) = pointer
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("name-"))
                .and_then(|s| s.strip_suffix(".id"))
            else {
                continue;
            };
            if hash.len() != 64 || HEXLOWER.decode_mut(hash.as_bytes(), &mut [0; 32]).is_err() {
                continue;
            }
            // A busy, unreadable or foreign workspace must neither hide
            // unrelated entries nor expose unverified names to the client.
            match self.entry(&pointer, include_other_builds) {
                Ok(entry) => entries.push(entry),
                Err(error) => tracing::debug!("skipping unavailable workspace: {error:#}"),
            }
        }
        entries.sort_unstable_by(|a, b| a.target.name.cmp(&b.target.name));
        Ok(entries)
    }

    fn entry(&self, pointer: &Path, include_other_builds: bool) -> Result<RecoveryEntry> {
        let (_registration, lease) = self.candidate(pointer, None)?;
        let saved_at_unix_ms = disk::saved_at_unix_ms(&lease.dir)?;
        let state = lease.state;
        let other = state.build_id != self.owner.build;
        ensure!(
            include_other_builds || !other,
            "workspace belongs to a different build"
        );
        Ok(RecoveryEntry {
            target: RecoveryTarget {
                name: state.name,
                id: state.workspace_id,
                generation: state.saved_generation,
            },
            saved_at_unix_ms,
            reason: match state.shutdown_state {
                _ if other => {
                    "different build (recover with the original laztty executable or use --discard)"
                }
                ShutdownState::Clean => "clean shutdown",
                ShutdownState::Running => "unclean shutdown",
                ShutdownState::Deleted => unreachable!("deleted workspace was filtered"),
            }
            .into(),
        })
    }

    // The launcher may retire binaries only after the last committed tree
    // has gone. Any ambiguous binding prevents collection.
    pub(crate) fn saved_builds(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut builds = std::collections::BTreeSet::new();
        verify_private_directory(&self.root)?;
        for item in fs::read_dir(&self.root)? {
            let pointer = item?.path();
            if pointer.extension().is_none_or(|ext| ext != "id") {
                continue;
            }
            let dir = self
                .lookup_pointer(&pointer)?
                .context("lost workspace binding")?;
            let state = self.read_owned(&dir)?;
            ensure!(
                self.pointer(&state.name) == pointer,
                "workspace binding changed"
            );
            if state.shutdown_state != ShutdownState::Deleted {
                builds.insert(state.build_id);
            }
        }
        Ok(builds)
    }

    pub(super) fn selected(&self, name: &str, id: &str, generation: u64) -> Result<(File, Lease)> {
        verify_private_directory(&self.root)?;
        self.candidate(&self.pointer(name), Some((name, id, generation)))
    }

    fn candidate(
        &self,
        pointer: &Path,
        expected: Option<(&str, &str, u64)>,
    ) -> Result<(File, Lease)> {
        let registration = lock(&pointer.with_extension("lock"))?;
        let dir = self
            .lookup_pointer(pointer)?
            .context("no saved workspace")?;
        let guard = acquire(&dir)?;
        let state = self.read_owned(&dir)?;
        ensure!(
            self.pointer(&state.name) == pointer,
            "workspace identity mismatch"
        );
        if let Some((name, id, generation)) = expected {
            ensure!(
                state.name == name
                    && state.workspace_id == id
                    && state.saved_generation == generation,
                "stale recovery request"
            );
        }
        ensure!(
            state.shutdown_state != ShutdownState::Deleted,
            "workspace was deleted"
        );
        read_owner(&dir)?.ensure_recoverable(&self.owner, &state)?;
        Ok((
            registration,
            Lease {
                #[cfg(test)]
                observation: self.observation.clone(),
                dir,
                _guard: guard,
                publish: None,
                was_clean: state.shutdown_state == ShutdownState::Clean,
                state,
            },
        ))
    }

    pub(in crate::session_server) fn recover_session(
        &self,
        target: &RecoveryTarget,
    ) -> Result<(ValidatedMux<()>, Writer)> {
        let lease = self.recover(&target.name, &target.id, target.generation)?;
        // The writer hands candidates to the session separately. The layout
        // supplied to the mux never carries argv.
        let layout = lease
            .state
            .layout
            .clone()
            .context("missing workspace layout")?
            .map_data(|_, _| ())
            .validate()?;
        Ok((layout, Writer::start(lease)?))
    }

    pub(in crate::session_server) fn discard(&self, target: &RecoveryTarget) -> Result<()> {
        let (_registration, mut lease) =
            self.selected(&target.name, &target.id, target.generation)?;
        let mut deleted = lease.state.clone();
        deleted.shutdown_state = ShutdownState::Deleted;
        deleted.layout = None;
        lease.commit(deleted)
    }
}
