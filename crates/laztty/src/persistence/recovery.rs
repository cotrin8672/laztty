//! Discovery returns only durable identity and status. Always reacquire both
//! locks and recheck the binding for an action based on an earlier list.
#[cfg(feature = "server")]
use super::Writer;
use super::{Lease, ShutdownState, Store, acquire, disk, lock, read_owner};
use crate::session_wire::{RecoveryEntry, RecoveryTarget};
use anyhow::{Context, Result, ensure};
use data_encoding::HEXLOWER;
#[cfg(feature = "server")]
use laztty_session::ValidatedMux;
use laztty_win_ipc::security::verify_private_directory;
use std::{
    fs::{self, File},
    path::Path,
};

impl Store {
    #[cfg(feature = "server")]
    pub(crate) fn conflict(&self, state: &super::Workspace) -> anyhow::Error {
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

    #[cfg(feature = "client")]
    pub(crate) fn list_recoverable(&self) -> Result<Vec<RecoveryEntry>> {
        self.list(false)
    }

    #[cfg(feature = "server")]
    pub(crate) fn list_saved(&self) -> Result<Vec<RecoveryEntry>> {
        self.list(true)
    }

    fn list(&self, include_other_builds: bool) -> Result<Vec<RecoveryEntry>> {
        let _reader = self.registry_guard(false)?;
        let mut entries =
            self.collect_saved(false, |lease| self.entry(lease, include_other_builds))?;
        entries.sort_unstable_by(|a, b| a.target.name.cmp(&b.target.name));
        Ok(entries)
    }

    pub(crate) fn collect_saved<T>(
        &self,
        maintenance: bool,
        mut visit: impl FnMut(Lease) -> Result<T>,
    ) -> Result<Vec<T>> {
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
            let _writer = maintenance.then(|| self.registry_guard(true)).transpose()?;
            match self
                .candidate(&pointer, None, maintenance)
                .and_then(|(_registration, lease)| visit(lease))
            {
                Ok(entry) => entries.push(entry),
                Err(error) => tracing::debug!("skipping unavailable workspace: {error:#}"),
            }
        }
        Ok(entries)
    }

    fn entry(&self, lease: Lease, include_other_builds: bool) -> Result<RecoveryEntry> {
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

    #[cfg(feature = "server")]
    pub(crate) fn selected(
        &self,
        name: &str,
        id: &str,
        generation: u64,
        maintenance: bool,
    ) -> Result<(File, File, Lease)> {
        let guard = self.registry_guard(maintenance)?;
        let (registration, lease) = self.candidate(
            &self.pointer(name),
            Some((name, id, generation)),
            maintenance,
        )?;
        Ok((guard, registration, lease))
    }

    fn candidate(
        &self,
        pointer: &Path,
        expected: Option<(&str, &str, u64)>,
        include_deleted: bool,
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
            include_deleted || state.shutdown_state != ShutdownState::Deleted,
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
                #[cfg(feature = "server")]
                publish: None,
                #[cfg(feature = "server")]
                was_clean: state.shutdown_state == ShutdownState::Clean,
                state,
            },
        ))
    }

    #[cfg(feature = "server")]
    pub(crate) fn recover_session(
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

    #[cfg(feature = "server")]
    pub(crate) fn discard(&self, target: &RecoveryTarget) -> Result<()> {
        let (_reader, _registration, mut lease) =
            self.selected(&target.name, &target.id, target.generation, false)?;
        let mut deleted = lease.state.clone();
        deleted.shutdown_state = ShutdownState::Deleted;
        deleted.layout = None;
        lease.commit(deleted)
    }
}
