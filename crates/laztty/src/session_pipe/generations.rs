//! A packaged server keeps its original ConPTY pair even when Scoop's
//! current junction moves. Registry entries contain identities, never paths
//! to execute: all file names are derived locally under a private root.
#[cfg(feature = "client")]
mod discover;
#[cfg(test)]
mod tests;

use super::{Endpoint, Identity, Scope, VerifiedImage, build::sha256, build_id};
use crate::persistence::{Owner, Store, atomic_write, read_bytes};
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::security::{
    ensure_private_directory, open_private_lock, verify_private_directory, verify_private_file,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

#[cfg(feature = "client")]
pub(crate) use discover::{
    Catalog, Destination, check_instance, check_target, forward_existing, routed,
};

pub(super) const MANIFEST: &str = "laztty-runtime.json";
const LEGACY_VIEW: &str = "laztty-view.exe";
const FILES: [&str; 3] = ["laztty.exe", "conpty.dll", "OpenConsole.exe"];
type Digests = BTreeMap<String, String>;

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && data_encoding::HEXLOWER
            .decode_mut(value.as_bytes(), &mut [0; 32])
            .is_ok()
}

fn hashes(bytes: &[u8], build: &str) -> Result<Digests> {
    runtime_hashes(bytes, build, false)
}

fn runtime_hashes(bytes: &[u8], build: &str, previous: bool) -> Result<Digests> {
    let hashes: Digests = serde_json::from_slice(bytes)?;
    // A previous generation can still own a live session. Only its original
    // client can attach to it, and its complete runtime must still be verified.
    let legacy = previous && hashes.get(LEGACY_VIEW).is_some_and(|hash| valid_hash(hash));
    ensure!(
        hashes.len() == FILES.len() + usize::from(legacy)
            && FILES
                .iter()
                .all(|name| hashes.get(*name).is_some_and(|v| valid_hash(v)))
            && hashes[FILES[0]] == build,
        "invalid laztty runtime manifest"
    );
    Ok(hashes)
}

fn checked_file(path: &Path, expected: &str, image: Option<&VerifiedImage>) -> Result<File> {
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    verify_private_file(&file)?;
    ensure!(
        image.is_some_and(|image| image.proves(&file, expected)) || sha256(&mut file)? == expected,
        "runtime hash mismatch for {}",
        path.display()
    );
    Ok(file)
}

fn package_contents(path: &Path, expected: &str, image: Option<&VerifiedImage>) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    ensure!(
        image.is_some_and(|image| image.proves(&file, expected))
            || sha256(bytes.as_slice())? == expected,
        "package changed during staging: {}",
        path.display()
    );
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    wire: u32,
    owner: Owner,
}

struct Registry {
    root: PathBuf,
    build: String,
    source: PathBuf,
    login: String,
    _exclusive: File,
}

impl Registry {
    fn open(exe: &Path, scope: Scope) -> Result<Option<Self>> {
        let source = exe.parent().context("missing executable directory")?;
        if scope != Scope::Logon || !source.join(MANIFEST).try_exists()? {
            return Ok(None);
        }
        let identity = Identity::current()?;
        if !identity.can_persist() {
            return Ok(None);
        }
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("missing LOCALAPPDATA")?);
        let root = Store::application_root(&base)?.join("runtimes");
        Ok(Some(Self::lock(
            root,
            source.into(),
            build_id()?,
            identity.pipe_scope(scope)?,
        )?))
    }

    fn lock(root: PathBuf, source: PathBuf, build: String, login: String) -> Result<Self> {
        ensure_private_directory(&root)?;
        let exclusive = open_private_lock(&root.join("registry.lock"))?;
        exclusive.lock()?;
        Ok(Self {
            root,
            source,
            build,
            login,
            _exclusive: exclusive,
        })
    }

    fn instance_file(&self, dir: &Path) -> PathBuf {
        dir.join(format!("server-{}.json", self.login))
    }

    fn stage(&self, image: Option<&VerifiedImage>) -> Result<PathBuf> {
        let dir = self.root.join(&self.build);
        ensure_private_directory(&dir)?;
        let mut bytes = Vec::new();
        File::open(self.source.join(MANIFEST))?
            .take(4097)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 4096, "oversized runtime manifest");
        let expected = hashes(&bytes, &self.build)?;
        for name in FILES {
            let path = dir.join(name);
            if path.try_exists()? {
                checked_file(&path, &expected[name], image)?;
            } else {
                let contents = package_contents(&self.source.join(name), &expected[name], image)?;
                atomic_write(&path, &contents)?;
            }
        }
        let manifest = dir.join(MANIFEST);
        if manifest.try_exists()? {
            ensure!(
                hashes(&read_bytes(&manifest, 4096)?, &self.build)? == expected,
                "inconsistent runtime set"
            );
        } else {
            atomic_write(&manifest, &bytes)?;
        }
        Ok(dir)
    }

    #[cfg(feature = "server")]
    fn register(&self, entry: &Registration, image: Option<&VerifiedImage>) -> Result<File> {
        // The launcher's lease prevents retirement, not file replacement.
        // Verify every file in this process. Only reuse the digest of the very
        // same executable still pinned open since this process identified it.
        let dir = self.stage(image)?;
        let lease = pin(&dir)?;
        atomic_write(&self.instance_file(&dir), &serde_json::to_vec(entry)?)?;
        Ok(lease)
    }
}

// Keep the generation alive between lookup and CreateProcessW. Independent
// servers take their own shared lease after winning the first pipe instance.
fn pin(dir: &Path) -> Result<File> {
    let lease = open_private_lock(&dir.join("in-use.lock"))?;
    lease.lock_shared()?;
    Ok(lease)
}

pub(super) fn server_binary(
    scope: Scope,
    image: Option<&VerifiedImage>,
) -> Result<(PathBuf, Option<File>)> {
    let exe = std::env::current_exe()?;
    let Some(registry) = Registry::open(&exe, scope)? else {
        return Ok((exe, None));
    };
    let dir = registry.stage(image)?;
    Ok((dir.join(FILES[0]), Some(pin(&dir)?)))
}

#[cfg(feature = "server")]
pub(super) fn register(
    endpoint: &Endpoint,
    instance: &str,
    image: Option<&VerifiedImage>,
) -> Result<Option<File>> {
    let exe = std::env::current_exe()?;
    let Some(registry) = Registry::open(&exe, endpoint.scope)? else {
        return Ok(None);
    };
    let entry = Registration {
        wire: crate::session_wire::VERSION,
        owner: Owner::current(&endpoint.build, instance, &endpoint.name)?,
    };
    registry.register(&entry, image).map(Some)
}

struct Runtime {
    #[cfg(feature = "client")]
    dir: PathBuf,
    #[cfg(feature = "client")]
    build: String,
    #[cfg(feature = "client")]
    registration: Option<Registration>,
    _lease: File,
}

// Ordinary launches need not enumerate or attach to prior generations.
// Use the same registry and per-runtime locks as discovery during cleanup.
#[cfg(feature = "server")]
pub(crate) fn retire_unused() -> Result<()> {
    Registry::discover().map(drop)
}

impl Registry {
    fn discover() -> Result<Vec<Runtime>> {
        let Some(registry) = Self::open(&std::env::current_exe()?, Scope::Logon)? else {
            return Ok(Vec::new());
        };
        registry.runtimes()
    }

    fn runtimes(&self) -> Result<Vec<Runtime>> {
        let mut runtimes = Vec::new();
        for item in fs::read_dir(&self.root)? {
            let item = item?;
            let Some(build) = item
                .file_name()
                .to_str()
                .filter(|s| valid_hash(s))
                .map(str::to_owned)
            else {
                continue;
            };
            if build == self.build {
                continue;
            }
            match self.runtime(item.path(), build) {
                Ok(Some(runtime)) => runtimes.push(runtime),
                Ok(None) => {}
                Err(error) => tracing::warn!("unavailable session generation: {error:#}"),
            }
        }
        Ok(runtimes)
    }

    fn runtime(&self, dir: PathBuf, build: String) -> Result<Option<Runtime>> {
        verify_private_directory(&dir)?;
        if retire(&dir, || {
            Ok(Store::local(&self.build, "inventory")?
                .saved_builds()?
                .contains(&build))
        })
        .is_ok()
        {
            return Ok(None);
        }
        #[cfg(feature = "client")]
        let path = self.instance_file(&dir);
        #[cfg(feature = "client")]
        let registration = if path.try_exists()? {
            Some(serde_json::from_slice(&read_bytes(&path, 4096)?)?)
        } else {
            None
        };
        Ok(Some(Runtime {
            _lease: pin(&dir)?,
            #[cfg(feature = "client")]
            dir,
            #[cfg(feature = "client")]
            build,
            #[cfg(feature = "client")]
            registration,
        }))
    }
}

pub(super) fn retire(dir: &Path, retained: impl FnOnce() -> Result<bool>) -> Result<()> {
    let lock = dir.join("in-use.lock");
    let lease = open_private_lock(&lock)?;
    lease.try_lock()?;
    let mut registrations = Vec::new();
    for item in fs::read_dir(dir)? {
        let file = item?;
        let name = file.file_name();
        let Some(hash) = name
            .to_str()
            .and_then(|name| name.strip_prefix("server-"))
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|s| valid_hash(s))
        else {
            continue;
        };
        let record: Registration = serde_json::from_slice(&read_bytes(&file.path(), 4096)?)?;
        record.owner.ensure_exited()?;
        registrations.push(dir.join(format!("server-{hash}.json")));
    }
    ensure!(!registrations.is_empty(), "no confirmed previous owner");
    ensure!(!retained()?, "saved workspace still requires this runtime");
    // Never recursively remove this directory or follow unknown entries.
    for name in FILES.into_iter().chain([MANIFEST, LEGACY_VIEW]) {
        let path = dir.join(name);
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    }
    for path in registrations {
        fs::remove_file(path)?;
    }
    drop(lease);
    fs::remove_file(lock)?;
    fs::remove_dir(dir)?;
    Ok(())
}
