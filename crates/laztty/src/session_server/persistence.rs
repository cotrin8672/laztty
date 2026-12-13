//! Workspace persistence is internal until users can recover and discard names.
//! Registry publication and a generation switch are separate atomic operations:
//! an unpublished first generation is an orphan, never a recovery candidate.
mod disk;
mod model;
mod owner;
#[cfg(test)]
mod tests;
mod writer;

use crate::session_pipe::{self, Scope};
use anyhow::{Context, Result, bail, ensure};
use data_encoding::HEXLOWER;
use laztty_win_ipc::security::{
    create_private_directory, current_user_sid, ensure_private_directory, verify_private_file,
    verify_user_directory,
};
use model::{ShutdownState, Workspace};
use owner::Owner;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, TryLockError},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
pub(super) use writer::Writer;

pub(super) struct Store {
    root: PathBuf,
    sid: String,
    owner: Owner,
}

fn lock(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    verify_private_file(&file)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("workspace is busy"),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

fn private_existing(path: &Path) -> Result<()> {
    // Never manufacture a missing directory while resolving a saved name.
    path.symlink_metadata()?;
    ensure_private_directory(path)?;
    Ok(())
}

impl Store {
    pub(super) fn local(build: &str, instance: &str) -> Result<Self> {
        let endpoint = session_pipe::endpoint_name(Scope::Logon)?;
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("missing LOCALAPPDATA")?);
        Self::under(&base, Owner::current(build, instance, &endpoint)?)
    }

    fn under(base: &Path, owner: Owner) -> Result<Self> {
        ensure!(base.is_absolute(), "invalid LOCALAPPDATA");
        let parent = base.join("laztty");
        match create_private_directory(&parent) {
            Ok(()) => verify_user_directory(&parent)?,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                verify_user_directory(&parent)?
            }
            Err(err) => return Err(err.into()),
        }
        let root = parent.join("workspaces");
        ensure_private_directory(&root)?;
        Self::open(root.join("v1"), owner)
    }

    #[cfg(test)]
    pub(super) fn isolated(root: PathBuf) -> Result<Self> {
        Self::open(root, Owner::current("test", "test", "test-pipe")?)
    }

    fn open(root: PathBuf, owner: Owner) -> Result<Self> {
        ensure_private_directory(&root)?;
        Ok(Self {
            root,
            owner,
            sid: current_user_sid()?,
        })
    }

    #[cfg(test)]
    pub(super) fn saved(&self, name: &str) -> Workspace {
        self.checked(&self.lookup(name).unwrap().unwrap(), name)
            .unwrap()
    }
    #[cfg(test)]
    pub(super) fn index_path(&self, name: &str) -> PathBuf {
        self.lookup(name).unwrap().unwrap().join("index.json")
    }

    fn pointer(&self, name: &str) -> PathBuf {
        self.root.join(format!(
            "name-{}.id",
            HEXLOWER.encode(&Sha256::digest(name.as_bytes()))
        ))
    }

    fn lookup(&self, name: &str) -> Result<Option<PathBuf>> {
        let raw = match disk::read_bytes(&self.pointer(name), 32) {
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
        private_existing(&dir)?;
        Ok(Some(dir))
    }

    fn checked(&self, dir: &Path, name: &str) -> Result<Workspace> {
        let state = disk::read(dir)?;
        ensure!(
            dir == self.root.join(&state.workspace_id)
                && state.name == name
                && state.owner_sid == self.sid,
            "workspace identity mismatch"
        );
        Ok(state)
    }

    fn reserve(&self, name: &str) -> Result<Lease> {
        private_existing(&self.root)?;
        let pointer = self.pointer(name);
        // Independent names can start concurrently. Keep this short-lived
        // reservation through the first commit only, including a failed launch.
        let reservation = lock(&pointer.with_extension("lock"))?;
        if let Some(dir) = self.lookup(name)? {
            let _guard = acquire(&dir)?;
            let prior = self.checked(&dir, name)?;
            ensure!(
                prior.shutdown_state == ShutdownState::Deleted,
                "a saved workspace already exists; recover or discard it first"
            );
        }
        let mut random = [0; 16];
        getrandom::fill(&mut random).context("generate workspace ID")?;
        let id = HEXLOWER.encode(&random);
        let dir = self.root.join(&id);
        create_private_directory(&dir)?;
        let guard = lock(&dir.join("lease.lock"))?;
        disk::atomic_write(&dir.join("owner.json"), &serde_json::to_vec(&self.owner)?)?;
        Ok(Lease {
            dir,
            _guard: guard,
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

    pub(super) fn create(&self, name: &str) -> Result<Writer> {
        Writer::start(self.reserve(name)?)
    }

    // The public recovery command is introduced in 8b-3. Require the exact
    // identity seen during enumeration, even if the name has since been reused.
    #[cfg_attr(not(test), allow(dead_code))]
    fn recover(&self, name: &str, id: &str, generation: u64) -> Result<Lease> {
        private_existing(&self.root)?;
        let _registration = lock(&self.pointer(name).with_extension("lock"))?;
        let dir = self.lookup(name)?.context("no saved workspace")?;
        let guard = acquire(&dir)?;
        let mut state = self.checked(&dir, name)?;
        ensure!(
            state.workspace_id == id && state.saved_generation == generation,
            "stale recovery request"
        );
        ensure!(
            state.shutdown_state != ShutdownState::Deleted,
            "workspace was deleted"
        );
        ensure!(
            state.build_id == self.owner.build,
            "workspace belongs to a different build"
        );
        let previous = read_owner(&dir)?;
        ensure!(
            previous.build == state.build_id,
            "inconsistent workspace owner"
        );
        previous.ensure_exited()?;
        // Both locks are held. Publish the epoch before replacing owner data.
        // If the second write fails, the old owner is already known dead and
        // the caller can enumerate again without restarting the server.
        state.last_run_epoch += 1;
        state.shutdown_state = ShutdownState::Running;
        state.saved_generation += 1;
        disk::commit(&dir, &state)?;
        disk::atomic_write(&dir.join("owner.json"), &serde_json::to_vec(&self.owner)?)
            .context("epoch committed but owner update failed; refresh workspace list")?;
        Ok(Lease {
            dir,
            _guard: guard,
            publish: None,
            state,
        })
    }
}

fn read_owner(dir: &Path) -> Result<Owner> {
    Ok(serde_json::from_slice(&disk::read_bytes(
        &dir.join("owner.json"),
        4096,
    )?)?)
}

fn acquire(dir: &Path) -> Result<File> {
    lock(&dir.join("lease.lock")).with_context(|| {
        read_owner(dir)
            .map(|o| format!("workspace held by {}", o.description()))
            .unwrap_or_else(|_| "cannot verify workspace owner".to_string())
    })
}

struct Lease {
    dir: PathBuf,
    _guard: File,
    publish: Option<(PathBuf, File)>,
    state: Workspace,
}

impl Lease {
    fn commit(&mut self, mut next: Workspace) -> Result<()> {
        ensure!(
            self.state.shutdown_state != ShutdownState::Deleted,
            "workspace was deleted"
        );
        private_existing(&self.dir)?;
        next.saved_generation = self
            .state
            .saved_generation
            .checked_add(1)
            .context("generation exhausted")?;
        disk::commit(&self.dir, &next)?;
        self.state = next;
        if let Some((pointer, _)) = &self.publish {
            disk::atomic_write(pointer, self.state.workspace_id.as_bytes())?;
            self.publish = None;
        }
        Ok(())
    }

    // The launch caller arrives in 8c-1. A failed disk commit must never
    // expose launch data or install the mutated copy as current.
    #[cfg_attr(not(test), allow(dead_code))]
    fn claim(&mut self, request: model::Claim) -> Result<model::Resume> {
        let mut next = self.state.clone();
        let candidate = next.claim(request)?;
        self.commit(next)?;
        Ok(candidate)
    }
}
