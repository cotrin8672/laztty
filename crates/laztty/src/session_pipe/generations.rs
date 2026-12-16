//! A packaged server keeps its original ConPTY pair even when Scoop's
//! current junction moves. Registry entries contain identities, never paths
//! to execute: all file names are derived locally under a private root.
mod discover;
#[cfg(test)]
mod tests;

use super::{Endpoint, Identity, Scope, VerifiedImage, build::sha256, build_id};
use crate::session_server::persistence::{Owner, Store, atomic_write, read_bytes};
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::security::{
    ensure_private_directory, open_private_lock, verify_private_directory, verify_private_file,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

pub(crate) use discover::{
    Catalog, Destination, check_instance, check_target, forward_existing, retire_unused, routed,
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
