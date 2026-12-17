//! A packaged server keeps its original ConPTY pair even when Scoop's
//! current junction moves. Registry entries contain identities, never paths
//! to execute: all file names are derived locally under a private root.
#[cfg(feature = "client")]
mod discover;
#[cfg(test)]
mod tests;

use super::{
    Endpoint, Identity, Role, Scope, VerifiedImage,
    build::{self, sha256},
    build_id,
};
use crate::persistence::{Owner, Store, atomic_write, read_bytes};
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::package::{PinnedRuntime, SIGNATURE, pin_file};
use laztty_win_ipc::security::{
    ensure_private_directory, open_private_lock, verify_private_directory, verify_private_file,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(feature = "client")]
pub(crate) use discover::{
    Catalog, Destination, check_instance, check_target, forward_existing, generation_list, routed,
};

pub(super) use laztty_win_ipc::package::MANIFEST;
const SPLIT_PREFIX: &str = "split-v1-";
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
    let mut file = pin_file(path)?;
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
        // Manifest presence selects staging only for legacy builds. A split
        // build always goes through signed verification, even if files are missing.
        if scope != Scope::Logon || (!build::SPLIT && !source.join(MANIFEST).try_exists()?) {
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

    fn runtime_dir(&self) -> PathBuf {
        self.root.join(runtime_name(&self.build, build::SPLIT))
    }

    fn split_dir(&self) -> PathBuf {
        self.root.join(runtime_name(&self.build, true))
    }

    fn stage_split(
        &self,
        package: &PinnedRuntime,
        pins: &'static [[u8; 32]],
    ) -> Result<PinnedRuntime> {
        ensure!(
            package.manifest().generation() == self.build,
            "wrong source generation"
        );
        let dir = self.split_dir();
        ensure_private_directory(&dir)?;
        // Manifest last: only complete a previously interrupted copy. Never
        // patch up a published directory or trust the lease as authentication.
        if !dir.join(MANIFEST).try_exists()? {
            let files = package.manifest().files().map(|(name, _)| name);
            for name in files.into_iter().chain([SIGNATURE, MANIFEST]) {
                let path = dir.join(name);
                if !path.try_exists()? {
                    atomic_write(&path, &fs::read(package.directory().join(name))?)?;
                }
            }
        }
        PinnedRuntime::staged(&dir, &self.build, pins)
    }

    fn stage(&self, image: Option<&VerifiedImage>) -> Result<PathBuf> {
        let dir = self.runtime_dir();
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
    fn staged_server(&self, package: &PinnedRuntime) -> Result<PathBuf> {
        let dir = self.split_dir();
        verify_private_directory(&dir)?;
        package.require_local_image(&dir.join(Role::Server.filename()), Role::Server)?;
        package.verify_private_files()?;
        Ok(dir)
    }

    #[cfg(feature = "server")]
    fn register(&self, entry: &Registration, image: Option<&VerifiedImage>) -> Result<File> {
        // The launcher's lease prevents retirement, not file replacement.
        // Verify every file in this process. Only reuse the digest of the very
        // same executable still pinned open since this process identified it.
        let dir = match build::split()? {
            Some(package) => self.staged_server(package)?,
            None => self.stage(image)?,
        };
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

// A legacy collector enumerates only plain 64-hex directories. It must never
// partially retire a new runtime. Pipe and workspace IDs remain unprefixed.
fn runtime_name(build: &str, split: bool) -> String {
    if split {
        format!("{SPLIT_PREFIX}{build}")
    } else {
        build.to_owned()
    }
}

pub(super) struct Launch {
    pub(super) exe: PathBuf,
    _lease: Option<File>,
    staged: Option<PinnedRuntime>,
}

impl Launch {
    pub(super) fn check_child(&self, process: &std::os::windows::io::OwnedHandle) -> Result<()> {
        if let Some(runtime) = self.staged.as_ref().or(build::split()?) {
            let path = laztty_win_ipc::process::image_path(process)?;
            runtime.require_local_image(Path::new(&path), Role::Server)?;
        }
        Ok(())
    }
}

pub(super) fn server_binary(scope: Scope, image: Option<&VerifiedImage>) -> Result<Launch> {
    let exe = build::role_path(Role::Server)?;
    let Some(registry) = Registry::open(&exe, scope)? else {
        return Ok(Launch {
            exe,
            _lease: None,
            staged: None,
        });
    };
    let (exe, staged) = match build::split()? {
        Some(package) => {
            let staged = registry.stage_split(package, build::pins())?;
            (staged.path(Role::Server), Some(staged))
        }
        None => (registry.stage(image)?.join(FILES[0]), None),
    };
    Ok(Launch {
        exe,
        _lease: Some(pin(&registry.runtime_dir())?),
        staged,
    })
}

#[cfg(feature = "server")]
pub(super) fn register(
    endpoint: &Endpoint,
    instance: &str,
    image: Option<&VerifiedImage>,
) -> Result<Option<File>> {
    let exe = build::role_path(Role::Server)?;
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
    #[cfg(feature = "client")]
    split: bool,
    _lease: File,
}

// Ordinary launches need not enumerate or attach to prior generations.
// Use the same registry and per-runtime locks as discovery during cleanup.
#[cfg(feature = "server")]
pub(crate) fn retire_unused() -> Result<()> {
    Registry::discover().map(drop)
}

fn generation_directory(name: &str) -> Option<(&str, bool)> {
    let (build, split) = name
        .strip_prefix(SPLIT_PREFIX)
        .map_or((name, false), |id| (id, true));
    valid_hash(build).then_some((build, split))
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
            let name = item.file_name();
            let Some((build, split)) = name.to_str().and_then(generation_directory) else {
                continue;
            };
            if build == self.build || (split && super::build::split()?.is_none()) {
                continue;
            }
            match self.runtime(item.path(), build, split) {
                Ok(Some(runtime)) => runtimes.push(runtime),
                Ok(None) => {}
                Err(error) => tracing::warn!("unavailable session generation: {error:#}"),
            }
        }
        Ok(runtimes)
    }

    fn runtime(&self, dir: PathBuf, build: &str, split: bool) -> Result<Option<Runtime>> {
        verify_private_directory(&dir)?;
        if retire(&dir, build, split, || {
            Ok(Store::local(&self.build, "inventory")?
                .saved_builds()?
                .contains(build))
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
            build: build.to_owned(),
            #[cfg(feature = "client")]
            registration,
            #[cfg(feature = "client")]
            split,
        }))
    }
}

pub(super) fn retire(
    dir: &Path,
    build: &str,
    split: bool,
    retained: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    use laztty_win_ipc::package::{Role, SIGNATURE};
    let role_files: &[&str] = if split {
        &[Role::Server.filename(), SIGNATURE]
    } else {
        &[LEGACY_VIEW]
    };
    let lock = dir.join("in-use.lock");
    let lease = open_private_lock(&lock)?;
    lease.try_lock()?;
    let mut registrations = Vec::new();
    for item in fs::read_dir(dir)? {
        let file = item?;
        let name = file.file_name();
        let name = name.to_str().context("unexpected runtime entry")?;
        if FILES.contains(&name)
            || role_files.contains(&name)
            || [MANIFEST, "in-use.lock"].contains(&name)
        {
            continue;
        }
        let Some(hash) = name
            .strip_prefix("server-")
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|s| valid_hash(s))
        else {
            anyhow::bail!("unexpected runtime entry");
        };
        let record: Registration = serde_json::from_slice(&read_bytes(&file.path(), 4096)?)?;
        ensure!(
            record.owner.build == build,
            "runtime registration does not match the generation"
        );
        record.owner.ensure_exited()?;
        registrations.push(dir.join(format!("server-{hash}.json")));
    }
    ensure!(!registrations.is_empty(), "no confirmed previous owner");
    ensure!(!retained()?, "saved workspace still requires this runtime");
    // Never recursively remove this directory or follow unknown entries.
    for name in FILES
        .into_iter()
        .chain([MANIFEST])
        .chain(role_files.iter().copied())
    {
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
