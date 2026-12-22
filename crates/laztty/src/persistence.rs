//! Registry publication and a generation switch are separate atomic operations:
//! an unpublished first generation is an orphan, never a recovery candidate.
pub(crate) mod disk;
#[cfg(feature = "server")]
pub(crate) mod model;
#[cfg(feature = "server")]
mod owner;
#[cfg(feature = "server")]
mod recovery;
#[cfg(feature = "server")]
mod retention;
#[cfg(all(test, feature = "server"))]
pub(crate) mod tests;
#[cfg(feature = "server")]
mod writer;

#[cfg(feature = "server")]
use crate::session_pipe::{self, Scope};
#[cfg(feature = "server")]
use anyhow::{Context, Result, bail, ensure};
#[cfg(feature = "server")]
use data_encoding::HEXLOWER;
pub(crate) use disk::{atomic_write, read_bytes};
#[cfg(feature = "server")]
use laztty_session::PaneId;
#[cfg(feature = "server")]
use laztty_win_ipc::security::{
    current_user_sid, ensure_private_directory, open_private_lock, verify_private_directory,
};
#[cfg(feature = "server")]
pub(crate) use model::{
    CwdSource, ExitState, OwnerKind, Relationship, Resume, VerificationSummary,
};
#[cfg(feature = "server")]
use model::{ShutdownState, Workspace};
#[cfg(feature = "server")]
pub(crate) use owner::Owner;
#[cfg(feature = "server")]
use sha2::{Digest, Sha256};
#[cfg(feature = "server")]
use std::{
    collections::BTreeMap,
    fs::{File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
#[cfg(all(test, feature = "server"))]
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
#[cfg(feature = "server")]
pub(crate) use writer::Writer;

#[cfg(feature = "server")]
pub(crate) type Candidates = BTreeMap<PaneId, Arc<Resume>>;

// A test may inspect a live writer's files without holding its workspace lease.
// Keep the entire read separate from publication and generation cleanup.
#[cfg(all(test, feature = "server"))]
type ObservationLock = std::sync::Arc<std::sync::Mutex<()>>;

#[cfg(feature = "server")]
pub(crate) struct Store {
    #[cfg(test)]
    observation: ObservationLock,
    pub(crate) root: PathBuf,
    pub(crate) sid: String,
    pub(crate) owner: Owner,
}

#[cfg(feature = "server")]
fn lock(path: &Path) -> Result<File> {
    let file = open_private_lock(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("workspace is busy"),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

#[cfg(feature = "server")]
impl Store {
    // Readers may run together. Maintenance takes this lock for just one
    // workspace so it cannot make an otherwise recoverable entry look busy.
    // A timeout fails the operation rather than returning an incomplete list.
    fn registry_guard(&self, maintenance: bool) -> Result<File> {
        verify_private_directory(&self.root)?;
        let guard = open_private_lock(&self.root.join("maintenance.lock"))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let result = if maintenance {
                guard.try_lock()
            } else {
                guard.try_lock_shared()
            };
            match result {
                Ok(()) => return Ok(guard),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error).context("workspace registry busy"),
            }
        }
    }

    pub(crate) fn local(build: &str, instance: &str) -> Result<Self> {
        let endpoint = session_pipe::endpoint_name(Scope::Logon)?;
        Self::under(
            &crate::app_dir::local()?,
            Owner::current(build, instance, &endpoint)?,
        )
    }

    fn under(application: &Path, owner: Owner) -> Result<Self> {
        let root = application.join("workspaces");
        ensure_private_directory(&root)?;
        Self::open(root.join("v1"), owner)
    }

    #[cfg(test)]
    pub(crate) fn isolated(root: PathBuf) -> Result<Self> {
        Self::open(root, Owner::current("test", "test", "test-pipe")?)
    }

    fn open(root: PathBuf, owner: Owner) -> Result<Self> {
        ensure_private_directory(&root)?;
        Ok(Self {
            #[cfg(test)]
            observation: ObservationLock::default(),
            root,
            owner,
            sid: current_user_sid()?,
        })
    }

    #[cfg(test)]
    pub(crate) fn saved(&self, name: &str) -> Workspace {
        self.observe(name, |dir| self.checked(dir, name)).unwrap()
    }

    #[cfg(test)]
    fn observe(
        &self,
        name: &str,
        read: impl FnOnce(&Path) -> Result<Workspace>,
    ) -> Result<Workspace> {
        let _guard = crate::lock_or_recover(&self.observation);
        let dir = self.lookup(name)?.context("no saved workspace")?;
        read(&dir)
    }

    #[cfg(test)]
    pub(crate) fn index_path(&self, name: &str) -> PathBuf {
        self.lookup(name).unwrap().unwrap().join("index.json")
    }

    fn pointer(&self, name: &str) -> PathBuf {
        self.root.join(format!(
            "name-{}.id",
            HEXLOWER.encode(&Sha256::digest(name.as_bytes()))
        ))
    }

    #[cfg(feature = "server")]
    pub(crate) fn lookup(&self, name: &str) -> Result<Option<PathBuf>> {
        self.lookup_pointer(&self.pointer(name))
    }

    fn lookup_pointer(&self, pointer: &Path) -> Result<Option<PathBuf>> {
        let raw = match disk::read_bytes(pointer, 32) {
            Ok(raw) => raw,
            Err(err)
                if err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        let id = std::str::from_utf8(&raw)?;
        ensure!(model::valid_id(id), "invalid workspace name binding");
        let dir = self.root.join(id);
        verify_private_directory(&dir)?;
        Ok(Some(dir))
    }

    #[cfg(feature = "server")]
    fn checked(&self, dir: &Path, name: &str) -> Result<Workspace> {
        let state = self.read_owned(dir)?;
        ensure!(state.name == name, "workspace identity mismatch");
        Ok(state)
    }

    fn read_owned(&self, dir: &Path) -> Result<Workspace> {
        self.read_owned_with_prior(dir).map(|(state, _)| state)
    }

    fn read_owned_with_prior(&self, dir: &Path) -> Result<(Workspace, Option<Workspace>)> {
        let (state, prior) = disk::read_with_prior(dir)?;
        ensure!(
            dir == self.root.join(&state.workspace_id) && state.owner_sid == self.sid,
            "workspace identity mismatch"
        );
        Ok((state, prior))
    }

    #[cfg(feature = "server")]
    pub(crate) fn reserve(&self, name: &str) -> Result<Lease> {
        let pointer = self.pointer(name);
        // Independent names can start concurrently. Keep this short-lived
        // reservation through the first commit only, including a failed launch.
        let reservation = {
            let _reader = self.registry_guard(false)?;
            lock(&pointer.with_extension("lock"))?
        };
        if let Some(dir) = self.lookup(name)? {
            let _guard = acquire(&dir)?;
            let prior = self.checked(&dir, name)?;
            if prior.shutdown_state != ShutdownState::Deleted {
                return Err(self.conflict(&prior));
            }
        }
        let mut random = [0; 16];
        getrandom::fill(&mut random).context("generate workspace ID")?;
        let id = HEXLOWER.encode(&random);
        let dir = self.root.join(&id);
        laztty_win_ipc::security::create_private_directory(&dir)?;
        let guard = lock(&dir.join("lease.lock"))?;
        disk::atomic_write(&dir.join("owner.json"), &serde_json::to_vec(&self.owner)?)?;
        Ok(Lease {
            #[cfg(test)]
            observation: self.observation.clone(),
            dir,
            _guard: guard,
            was_clean: false,
            publish: Some((pointer, reservation)),
            state: Workspace {
                schema_version: model::SCHEMA_VERSION,
                workspace_id: id,
                name: name.to_owned(),
                owner_sid: self.sid.clone(),
                build_id: self.owner.build.clone(),
                saved_generation: 0,
                last_run_epoch: 1,
                shutdown_state: ShutdownState::Running,
                layout: None,
            },
        })
    }

    #[cfg(feature = "server")]
    pub(crate) fn create(&self, name: &str) -> Result<Writer> {
        Writer::start(self.reserve(name)?)
    }

    // Require the exact identity seen during enumeration, even if the name
    // has since been reused.
    #[cfg(feature = "server")]
    fn recover(&self, name: &str, id: &str, generation: u64) -> Result<Lease> {
        let (_reader, _registration, mut lease) = self.selected(name, id, generation, false)?;
        let owner_path = lease.dir.join("owner.json");
        // If a prior cross-build recovery committed an epoch but failed to
        // replace owner.json, only that build may finish updating owner.json
        // before advancing the epoch again. Allowing a third build to advance
        // the epoch and fail would shift `prior` away from `owner.json` and
        // orphan the workspace.
        if read_owner(&lease.dir)?.build != lease.state.build_id {
            ensure!(
                lease.state.build_id == self.owner.build,
                "interrupted cross-build restore for build {} must be retried by that build or discarded",
                lease.state.build_id
            );
            disk::atomic_write(
                &owner_path,
                &serde_json::to_vec(&self.owner.restoring(&lease.state))?,
            )
            .context(
                "owner update failed while completing cross-build restore; refresh workspace list",
            )?;
        }
        // Both locks are held. Publish the epoch and new build ownership before
        // replacing owner data. If the second write fails the prior owner is
        // dead or still marked as an unpublished restore, so the new generation
        // remains eligible.
        let mut next = lease.state.clone();
        next.build_id = self.owner.build.clone();
        next.last_run_epoch += 1;
        next.shutdown_state = ShutdownState::Running;
        lease.commit(next)?;
        disk::atomic_write(
            &owner_path,
            &serde_json::to_vec(&self.owner.restoring(&lease.state))?,
        )
        .context("epoch committed but owner update failed; refresh workspace list")?;
        Ok(lease)
    }
}

#[cfg(feature = "server")]
fn read_owner(dir: &Path) -> Result<Owner> {
    Ok(serde_json::from_slice(&disk::read_bytes(
        &dir.join("owner.json"),
        4096,
    )?)?)
}

#[cfg(feature = "server")]
pub(crate) fn acquire(dir: &Path) -> Result<File> {
    lock(&dir.join("lease.lock")).with_context(|| {
        read_owner(dir)
            .map(|o| format!("workspace held by {}", o.description()))
            .unwrap_or_else(|_| "cannot verify workspace owner".to_string())
    })
}

#[cfg(feature = "server")]
pub(crate) struct Lease {
    #[cfg(test)]
    observation: ObservationLock,
    pub(crate) dir: PathBuf,
    _guard: File,
    #[cfg(feature = "server")]
    was_clean: bool,
    #[cfg(feature = "server")]
    publish: Option<(PathBuf, File)>,
    pub(crate) state: Workspace,
}

#[cfg(feature = "server")]
impl Lease {
    pub(crate) fn commit(&mut self, mut next: Workspace) -> Result<()> {
        ensure!(
            self.state.shutdown_state != ShutdownState::Deleted,
            "workspace was deleted"
        );
        verify_private_directory(&self.dir)?;
        next.saved_generation = self
            .state
            .saved_generation
            .checked_add(1)
            .context("generation exhausted")?;
        #[cfg(test)]
        let _observation = crate::lock_or_recover(&self.observation);
        disk::commit(&self.dir, &next)?;
        self.state = next;
        if let Some((pointer, _)) = &self.publish {
            disk::atomic_write(pointer, self.state.workspace_id.as_bytes())?;
            self.publish = None;
        }
        Ok(())
    }

    #[cfg(test)]
    fn claim(&mut self, request: model::Claim) -> Result<model::Resume> {
        let mut next = self.state.clone();
        let candidate = next.claim(request)?;
        self.commit(next)?;
        Ok(candidate)
    }
}
