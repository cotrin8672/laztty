//! The caller holds the workspace lock. The index replacement is the only
//! commit point. Neither recovery nor cleanup enumerates unreferenced files.
#[cfg(feature = "server")]
use super::model::{ShutdownState, Workspace};
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::security::{create_private_file, verify_private_file};
#[cfg(feature = "server")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "server")]
use sha2::{Digest, Sha256};
#[cfg(feature = "server")]
use std::fs;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tempfile::{Builder, NamedTempFile};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION},
    Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
};

#[cfg(all(test, feature = "server"))]
mod tests;

#[cfg(feature = "server")]
const INDEX: &str = "index.json";
#[cfg(feature = "server")]
const INDEX_LIMIT: usize = 4096;
#[cfg(feature = "server")]
const WORKSPACE_LIMIT: usize = 4 << 20;
#[cfg(feature = "server")]
const RANDOM_CHARS: usize = 16;

#[cfg(feature = "server")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema_version: u32,
    current: Generation,
    previous: Option<Generation>,
}

#[cfg(feature = "server")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    number: u64,
    suffix: String,
    sha256: String,
}

fn sharing_violation(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
}

fn retry_sharing<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        match operation() {
            Err(error) if sharing_violation(&error) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10))
            }
            result => return result,
        }
    }
}

fn open_private(path: &Path) -> io::Result<File> {
    let file = retry_sharing(|| {
        File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    })?;
    verify_private_file(&file)?;
    Ok(file)
}

pub(crate) fn read_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file =
        open_private(path).with_context(|| format!("open private file {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "{} exceeds {limit} bytes",
        path.display()
    );
    Ok(bytes)
}

fn write_synced(file: &mut NamedTempFile, bytes: &[u8]) -> io::Result<()> {
    verify_private_file(file.as_file())?;
    file.write_all(bytes)?;
    file.as_file().sync_all()
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("missing parent directory")?;
    match open_private(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut file = Builder::new().make_in(dir, create_private_file)?;
    write_synced(&mut file, bytes)?;
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        #[cfg(all(test, feature = "server"))]
        tests::interrupt_replacement(path, "before");
        // MoveFileExW can report ACCESS_DENIED for a reader even with
        // FILE_SHARE_DELETE. Only retry this precise operation after checks.
        match file.persist(path) {
            Ok(_) => break,
            Err(err)
                if sharing_violation(&err.error)
                    || err.error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) =>
            {
                if Instant::now() >= deadline {
                    return Err(
                        anyhow::Error::new(err.error).context(BlockedReplacement(path.to_owned()))
                    );
                }
                file = err.file;
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return Err(err.error).with_context(|| format!("replace {}", path.display()));
            }
        }
    }
    #[cfg(all(test, feature = "server"))]
    tests::interrupt_replacement(path, "after");
    Ok(())
}

#[derive(Debug)]
struct BlockedReplacement(PathBuf);

impl std::fmt::Display for BlockedReplacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot replace {}", self.0.display())
    }
}

#[cfg(feature = "server")]
pub(super) fn should_retry(error: &anyhow::Error) -> bool {
    error.is::<BlockedReplacement>()
        || error
            .downcast_ref::<io::Error>()
            .is_some_and(sharing_violation)
}

#[cfg(feature = "server")]
fn checksum(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

#[cfg(feature = "server")]
impl Generation {
    fn path(&self, dir: &Path) -> Result<PathBuf> {
        ensure!(
            self.suffix.len() == RANDOM_CHARS
                && self.suffix.bytes().all(|c| c.is_ascii_alphanumeric()),
            "invalid generation suffix"
        );
        Ok(dir.join(format!("generation-{}-{}.json", self.number, self.suffix)))
    }

    fn load(&self, dir: &Path) -> Result<Workspace> {
        let path = self.path(dir)?;
        let bytes = read_bytes(&path, WORKSPACE_LIMIT)
            .with_context(|| format!("cannot read generation {}", self.number))?;
        ensure!(
            checksum(&bytes) == self.sha256,
            "generation {} checksum mismatch",
            self.number
        );
        let state: Workspace = serde_json::from_slice(&bytes)?;
        state.validate()?;
        ensure!(state.saved_generation == self.number, "generation mismatch");
        // Nested layout types may otherwise silently discard unknown fields.
        ensure!(
            serde_json::to_vec(&state)? == bytes,
            "non-canonical workspace JSON"
        );
        Ok(state)
    }

    #[cfg(feature = "server")]
    fn create(dir: &Path, state: &Workspace) -> Result<Self> {
        let bytes = serde_json::to_vec(state)?;
        ensure!(
            bytes.len() <= WORKSPACE_LIMIT,
            "workspace exceeds {WORKSPACE_LIMIT} bytes"
        );
        let number = state.saved_generation;
        let prefix = format!("generation-{number}-");
        let mut file = Builder::new()
            .prefix(&prefix)
            .rand_bytes(RANDOM_CHARS)
            .suffix(".json")
            .make_in(dir, create_private_file)?;
        write_synced(&mut file, &bytes)?;
        let suffix = file
            .path()
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.strip_prefix(&prefix))
            .context("invalid generation filename")?
            .to_owned();
        let generation = Self {
            number,
            suffix,
            sha256: checksum(&bytes),
        };
        ensure!(
            generation.load(dir)? == *state,
            "workspace did not round-trip"
        );
        file.keep().map_err(|error| error.error)?;
        Ok(generation)
    }
}

#[cfg(feature = "server")]
fn verify_successor(before: &Workspace, after: &Workspace) -> Result<()> {
    let epoch_advanced = before.last_run_epoch.checked_add(1) == Some(after.last_run_epoch);
    ensure!(
        before.workspace_id == after.workspace_id
            && before.name == after.name
            && before.owner_sid == after.owner_sid
            && (before.build_id == after.build_id
                || (epoch_advanced && after.shutdown_state == ShutdownState::Running)),
        "workspace identity changed"
    );
    ensure!(
        before.shutdown_state != ShutdownState::Deleted,
        "deleted workspace cannot advance"
    );
    ensure!(
        before.last_run_epoch == after.last_run_epoch || epoch_advanced,
        "invalid run epoch transition"
    );
    ensure!(
        before.saved_generation.checked_add(1) == Some(after.saved_generation),
        "non-consecutive workspace generation"
    );
    Ok(())
}

#[cfg(feature = "server")]
fn load(dir: &Path, bytes: &[u8]) -> Result<(Index, Workspace, Option<Workspace>)> {
    let index: Index = serde_json::from_slice(bytes)?;
    ensure!(index.schema_version == 1, "unsupported workspace index");
    let current = index
        .current
        .load(dir)
        .context("invalid current workspace")?;
    let prior = if let Some(previous) = &index.previous {
        let prior = previous.load(dir).context("invalid previous workspace")?;
        verify_successor(&prior, &current)?;
        Some(prior)
    } else {
        ensure!(current.saved_generation == 1, "missing previous generation");
        None
    };
    Ok((index, current, prior))
}

#[cfg(feature = "server")]
pub(super) fn saved_at_unix_ms(dir: &Path) -> Result<u64> {
    let modified = open_private(&dir.join(INDEX))?.metadata()?.modified()?;
    Ok(modified
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

#[cfg(all(test, feature = "server"))]
pub(crate) fn read(dir: &Path) -> Result<Workspace> {
    read_with_prior(dir).map(|(state, _)| state)
}

#[cfg(feature = "server")]
pub(crate) fn read_with_prior(dir: &Path) -> Result<(Workspace, Option<Workspace>)> {
    let bytes = read_bytes(&dir.join(INDEX), INDEX_LIMIT)?;
    load(dir, &bytes).map(|(_, state, prior)| (state, prior))
}

// Only the generations referenced by the verified index belong to this removal.
#[cfg(feature = "server")]
pub(super) fn committed_files(dir: &Path, expected: &Workspace) -> Result<Vec<PathBuf>> {
    let path = dir.join(INDEX);
    let (index, state, _) = load(dir, &read_bytes(&path, INDEX_LIMIT)?)?;
    ensure!(&state == expected, "workspace changed before cleanup");
    let mut files = vec![path, index.current.path(dir)?];
    if let Some(previous) = index.previous {
        files.push(previous.path(dir)?);
    }
    Ok(files)
}

#[cfg(feature = "server")]
pub(super) fn commit(dir: &Path, state: &Workspace) -> Result<()> {
    state.validate()?;
    let path = dir.join(INDEX);
    let (previous, obsolete) = match read_bytes(&path, INDEX_LIMIT) {
        Ok(bytes) => {
            // Once an index exists, even a missing generation is corruption.
            let (index, current, _) = load(dir, &bytes)?;
            verify_successor(&current, state)?;
            (Some(index.current), index.previous)
        }
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            ensure!(state.saved_generation == 1, "initial generation must be 1");
            (None, None)
        }
        Err(error) => return Err(error),
    };
    let index = Index {
        schema_version: 1,
        current: Generation::create(dir, state)?,
        previous,
    };
    if let Err(error) = atomic_write(&path, &serde_json::to_vec(&index)?) {
        // An ordinary sharing failure may be retried many times. Only the
        // unpublished file created by this attempt is safe to remove.
        if let Ok(unpublished) = index.current.path(dir) {
            let _ = fs::remove_file(unpublished);
        }
        return Err(error);
    }
    // Never convert a committed write to a failed one because of cleanup.
    if let Some(old) = obsolete
        && let Ok(path) = old.path(dir)
    {
        let _ = retry_sharing(|| fs::remove_file(&path));
    }
    Ok(())
}
