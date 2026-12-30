//! A packaged split server keeps its original ConPTY pair even when Scoop's
//! current junction moves. Registry entries contain identities, never paths
//! to execute: all file names are derived locally under a private root.
#[cfg(all(test, feature = "server"))]
mod tests;

#[cfg(feature = "server")]
use super::Endpoint;
use super::{Identity, Role, Scope, build, build_id};
#[cfg(feature = "server")]
use crate::persistence::Owner;
use crate::persistence::atomic_write;
#[cfg(feature = "server")]
use crate::persistence::read_bytes;
#[cfg(feature = "server")]
use anyhow::Context;
use anyhow::{Result, ensure};
use laztty_win_ipc::package::{MANIFEST, PinnedRuntime, SIGNATURE};
#[cfg(feature = "server")]
use laztty_win_ipc::security::verify_private_directory;
use laztty_win_ipc::security::{ensure_private_directory, open_private_lock};
#[cfg(feature = "server")]
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

const SPLIT_PREFIX: &str = "split-v1-";
// Only cleanup of stopped 0.5 directories still knows this file.
#[cfg(feature = "server")]
const LEGACY_VIEW: &str = "laztty-view.exe";
const LEASE_FILE: &str = "in-use.lock";
#[cfg(feature = "server")]
const FILES: [&str; 3] = ["laztty.exe", "conpty.dll", "OpenConsole.exe"];

#[cfg(feature = "server")]
fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && data_encoding::HEXLOWER
            .decode_mut(value.as_bytes(), &mut [0; 32])
            .is_ok()
}

#[cfg(feature = "server")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    wire: u32,
    owner: Owner,
}

struct Registry {
    root: PathBuf,
    build: String,
    #[cfg(feature = "server")]
    login: String,
    _exclusive: File,
}

impl Registry {
    /// Only the signed split build stages generations. A combined development
    /// build runs its server in place.
    fn open(scope: Scope) -> Result<Option<(Self, &'static PinnedRuntime)>> {
        let Some(package) = build::split()? else {
            return Ok(None);
        };
        let identity = Identity::current()?;
        if scope != Scope::Logon || !identity.can_persist() {
            return Ok(None);
        }
        let root = crate::app_dir::local()?.join("runtimes");
        let registry = Self::lock(root, build_id()?, identity.pipe_scope(scope)?)?;
        Ok(Some((registry, package)))
    }

    fn lock(root: PathBuf, build: String, login: String) -> Result<Self> {
        ensure_private_directory(&root)?;
        let exclusive = open_private_lock(&root.join("registry.lock"))?;
        exclusive.lock()?;
        #[cfg(not(feature = "server"))]
        let _ = login;
        Ok(Self {
            root,
            build,
            #[cfg(feature = "server")]
            login,
            _exclusive: exclusive,
        })
    }

    #[cfg(feature = "server")]
    fn instance_file(&self, dir: &Path) -> PathBuf {
        dir.join(format!("server-{}.json", self.login))
    }

    fn split_dir(&self) -> PathBuf {
        self.root.join(format!("{SPLIT_PREFIX}{}", self.build))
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
            #[cfg(feature = "client")]
            super::cef_runtime::stage(package.directory(), &dir)?;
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

    #[cfg(feature = "server")]
    fn staged_server(&self, package: &PinnedRuntime) -> Result<PathBuf> {
        let dir = self.split_dir();
        verify_private_directory(&dir)?;
        package.require_local_image(&dir.join(Role::Server.filename()), Role::Server)?;
        package.verify_private_files()?;
        Ok(dir)
    }

    #[cfg(feature = "server")]
    fn register(&self, entry: &Registration, package: &PinnedRuntime) -> Result<File> {
        // The launcher's lease prevents retirement, not file replacement.
        let dir = self.staged_server(package)?;
        let lease = pin(&dir)?;
        atomic_write(&self.instance_file(&dir), &serde_json::to_vec(entry)?)?;
        Ok(lease)
    }
}

// Keep the generation alive between lookup and CreateProcessW. Independent
// servers take their own shared lease after winning the first pipe instance.
fn pin(dir: &Path) -> Result<File> {
    let lease = open_private_lock(&dir.join(LEASE_FILE))?;
    lease.lock_shared()?;
    Ok(lease)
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

pub(super) fn server_binary(scope: Scope) -> Result<Launch> {
    let Some((registry, package)) = Registry::open(scope)? else {
        return Ok(Launch {
            exe: build::role_path(Role::Server)?,
            _lease: None,
            staged: None,
        });
    };
    let staged = registry.stage_split(package, build::pins())?;
    Ok(Launch {
        exe: staged.path(Role::Server),
        _lease: Some(pin(&registry.split_dir())?),
        staged: Some(staged),
    })
}

#[cfg(feature = "server")]
pub(super) fn register(endpoint: &Endpoint, instance: &str) -> Result<Option<File>> {
    let Some((registry, package)) = Registry::open(endpoint.scope)? else {
        return Ok(None);
    };
    let entry = Registration {
        wire: crate::session_wire::VERSION,
        owner: Owner::current(&endpoint.build, instance, &endpoint.name)?,
    };
    registry.register(&entry, package).map(Some)
}

// Ordinary launches need not enumerate or attach to prior generations.
// Use the same registry and per-runtime locks during cleanup.
#[cfg(feature = "server")]
pub(crate) fn retire_unused() -> Result<()> {
    let Some((registry, _)) = Registry::open(Scope::Logon)? else {
        return Ok(());
    };
    registry.retire_others()
}

#[cfg(feature = "server")]
fn generation_directory(name: &str) -> Option<(&str, bool)> {
    let (build, split) = name
        .strip_prefix(SPLIT_PREFIX)
        .map_or((name, false), |id| (id, true));
    valid_hash(build).then_some((build, split))
}

impl Registry {
    #[cfg(feature = "server")]
    fn retire_others(&self) -> Result<()> {
        for item in fs::read_dir(&self.root)? {
            let item = item?;
            let name = item.file_name();
            let Some((build, split)) = name.to_str().and_then(generation_directory) else {
                continue;
            };
            if split && build == self.build {
                continue;
            }
            let dir = item.path();
            if let Err(error) = verify_private_directory(&dir) {
                tracing::warn!("unavailable session generation: {error:#}");
                continue;
            }
            let _ = retire(&dir, build, split);
        }
        Ok(())
    }
}

#[cfg(feature = "server")]
pub(super) fn retire(dir: &Path, build: &str, split: bool) -> Result<()> {
    let role_files: &[&str] = if split {
        &[Role::Server.filename(), SIGNATURE]
    } else {
        &[LEGACY_VIEW]
    };
    let runtime_files = FILES
        .into_iter()
        .chain([MANIFEST])
        .chain(role_files.iter().copied());
    let lock = dir.join(LEASE_FILE);
    let lease = open_private_lock(&lock)?;
    lease.try_lock()?;
    let mut registrations = Vec::new();
    let mut cef = false;
    for item in fs::read_dir(dir)? {
        let file = item?;
        let name = file.file_name();
        let name = name.to_str().context("unexpected runtime entry")?;
        if name == LEASE_FILE || runtime_files.clone().any(|known| known == name) {
            continue;
        }
        if split && name == "cef" {
            cef = true;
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
    // Never recursively remove this directory or follow unknown entries.
    if cef {
        super::cef_runtime::retire(&dir.join("cef"))?;
    }
    for name in runtime_files {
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
