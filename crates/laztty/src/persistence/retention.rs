//! Automatic names are not distinguishable by spelling. Keep provenance outside
//! the strict v1 schema so old readers can still recover the workspace.
use super::{Lease, ShutdownState, Store, Writer, disk, read_owner};
use crate::session_wire::RecoveryTarget;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MARKER: &str = "automatic.json";
mod policy;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Automatic {
    workspace_id: String,
    generation: u64,
    observed_ms: u64,
}

impl Automatic {
    fn save(&self, dir: &Path) -> Result<()> {
        disk::atomic_write(&dir.join(MARKER), &serde_json::to_vec(self)?)
    }

    fn stopped(lease: &Lease) -> Result<Self> {
        let bytes = disk::read_bytes(&lease.dir.join(MARKER), 256)?;
        let marker: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            marker.workspace_id == lease.state.workspace_id
                && marker.generation <= lease.state.saved_generation
                && (marker.generation == 0) == (marker.observed_ms == 0),
            "invalid automatic workspace marker"
        );
        // Recovery can allow retries by a still-running owner. Cleanup cannot.
        read_owner(&lease.dir)?.ensure_exited()?;
        Ok(marker)
    }
}

struct Candidate {
    target: RecoveryTarget,
    deleted: bool,
    saved_ms: u64,
    observed_ms: u64,
}

impl Candidate {
    fn observe(lease: Lease, now: u64) -> Result<Self> {
        let mut marker = Automatic::stopped(&lease)?;
        let saved_ms = disk::saved_at_unix_ms(&lease.dir)?;
        let state = lease.state;
        let deleted = state.shutdown_state == ShutdownState::Deleted;
        // Even an idle workspace may have crashed only moments ago. Every
        // restore advances the generation before ownership changes.
        if !deleted && marker.generation != state.saved_generation {
            marker.generation = state.saved_generation;
            marker.observed_ms = now;
            marker.save(&lease.dir)?;
        }
        Ok(Self {
            target: RecoveryTarget {
                name: state.name,
                id: state.workspace_id,
                generation: state.saved_generation,
            },
            deleted,
            saved_ms,
            observed_ms: marker.observed_ms,
        })
    }
}

fn remove_unused_file(path: PathBuf) {
    if let Err(error) = fs::remove_file(&path) {
        tracing::warn!(path = %path.display(), "unused workspace file remains: {error}");
    }
}

impl Lease {
    pub(crate) fn start_automatic(self) -> Result<Writer> {
        ensure!(self.publish.is_some(), "expected an unpublished workspace");
        let marker = Automatic {
            workspace_id: self.state.workspace_id.clone(),
            generation: 0,
            observed_ms: 0,
        };
        if let Err(error) = marker.save(&self.dir) {
            // Never delete the object that prevented marker creation.
            self.release_unused();
            return Err(error);
        }
        Writer::start(self)
    }

    fn release_unused(self) {
        remove_unused_file(self.dir.join("owner.json"));
        drop(self._guard);
        remove_unused_file(self.dir.join("lease.lock"));
        if let Err(error) = fs::remove_dir(&self.dir) {
            tracing::warn!(path = %self.dir.display(), "preserving remaining workspace files: {error}");
        }
    }
}

impl Store {
    pub(crate) fn create_auto(&self, name: &str) -> Result<Writer> {
        self.reserve(name)?.start_automatic()
    }

    pub(crate) fn prune_automatic(&self) -> Result<usize> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        self.prune_at(now.as_millis().try_into()?)
    }

    pub(crate) fn prune_at(&self, now: u64) -> Result<usize> {
        let (deleted, mut candidates): (Vec<_>, Vec<_>) = self
            .collect_saved(true, |lease| Candidate::observe(lease, now))?
            .into_iter()
            .partition(|candidate| candidate.deleted);
        candidates.sort_unstable_by(|a, b| {
            (Reverse(a.saved_ms), &a.target.name).cmp(&(Reverse(b.saved_ms), &b.target.name))
        });
        let mut removed = 0;
        for (rank, candidate) in deleted
            .into_iter()
            .enumerate()
            .chain(candidates.into_iter().enumerate())
        {
            if !policy::eligible(
                candidate.deleted,
                rank,
                now,
                candidate.saved_ms,
                candidate.observed_ms,
            ) {
                continue;
            }
            match self.remove_automatic(candidate) {
                Ok(()) => removed += 1,
                Err(error) => tracing::warn!("could not remove expired workspace: {error:#}"),
            }
        }
        Ok(removed)
    }

    #[cfg(test)]
    pub(crate) fn remove_after_collection(&self, now: u64, change: impl FnOnce()) -> Result<()> {
        let mut candidates = self.collect_saved(true, |lease| Candidate::observe(lease, now))?;
        assert_eq!(candidates.len(), 1);
        change();
        self.remove_automatic(candidates.remove(0))
    }

    fn remove_automatic(&self, candidate: Candidate) -> Result<()> {
        let target = &candidate.target;
        let (_writer, registration, lease) =
            self.selected(&target.name, &target.id, target.generation, true)?;
        let marker = Automatic::stopped(&lease)?;
        ensure!(
            (lease.state.shutdown_state == ShutdownState::Deleted) == candidate.deleted
                && policy::matches_marker(
                    candidate.deleted,
                    (target.generation, candidate.observed_ms),
                    (marker.generation, marker.observed_ms)
                )
                && disk::saved_at_unix_ms(&lease.dir)? == candidate.saved_ms,
            "automatic workspace changed during cleanup"
        );
        let files = disk::committed_files(&lease.dir, &lease.state)?;
        // Unpublish under both locks before removing any data. An interrupted
        // cleanup leaves unreachable files, never a broken live binding.
        let pointer = self.pointer(&target.name);
        fs::remove_file(&pointer)?;
        // The name has been retired. Cleanup failures cannot undo this.
        for path in files {
            remove_unused_file(path);
        }
        remove_unused_file(lease.dir.join(MARKER));
        lease.release_unused();
        drop(registration);
        // Keep the registry guard through lock removal. A concurrent older
        // server holding this file also denies FILE_SHARE_DELETE.
        remove_unused_file(pointer.with_extension("lock"));
        Ok(())
    }
}
