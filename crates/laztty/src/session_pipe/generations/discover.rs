use super::*;
#[cfg(test)]
mod tests;
use crate::session_wire::{self as wire, RecoveryEntry, RecoveryTarget, Reply, Request};
use std::{
    process::{Command, Stdio},
    sync::{OnceLock, mpsc},
    thread,
    time::Duration,
};

/// Recheck the particular owner after starting a compatible client. A name
/// alone could have been reused while its process was being launched.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Binding {
    Running(String),
    Saved(RecoveryTarget),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Destination<'a> {
    Running(&'a str),
    Saved(&'a str),
}

impl Binding {
    fn validate(&self, destination: Option<Destination<'_>>) -> Result<()> {
        match (self, destination) {
            (Self::Running(_), Some(Destination::Running(_))) => Ok(()),
            (Self::Saved(target), Some(Destination::Saved(name))) if target.name == name => Ok(()),
            _ => anyhow::bail!("wrong command for routed session"),
        }
    }

    fn check_instance(&self, instance: &str) -> Result<()> {
        if let Self::Running(expected) = self {
            ensure!(
                expected == instance,
                "the session server changed during attachment"
            );
        }
        Ok(())
    }

    fn check_target(&self, target: &RecoveryTarget) -> Result<()> {
        ensure!(
            matches!(self, Self::Saved(expected) if expected == target),
            "saved workspace changed during routing"
        );
        Ok(())
    }
}

struct Route {
    binding: Binding,
    _lease: File,
}

static ROUTED: OnceLock<Route> = OnceLock::new();

pub(crate) fn routed(binding: &str) -> Result<()> {
    let binding = serde_json::from_str(binding)?;
    let exe = std::env::current_exe()?;
    let registry = Registry::open(&exe, Scope::Logon)?.context("missing compatible runtime")?;
    install(&ROUTED, &exe, &registry, binding)
}

fn install(
    slot: &OnceLock<Route>,
    exe: &Path,
    registry: &Registry,
    binding: Binding,
) -> Result<()> {
    let dir = registry.root.join(&registry.build);
    verify_private_directory(&dir)?;
    ensure!(
        exe.canonicalize()? == dir.join(FILES[0]).canonicalize()?,
        "unexpected compatible runtime"
    );
    // Also pin the child itself: the calling launcher might be terminated
    // before this GUI or stdio connection closes.
    let route = Route {
        binding,
        _lease: pin(&dir)?,
    };
    slot.set(route)
        .map_err(|_| anyhow::anyhow!("nested session routing"))
}

pub(crate) fn check_instance(instance: &str) -> Result<()> {
    if let Some(route) = ROUTED.get() {
        route.binding.check_instance(instance)?;
    }
    Ok(())
}

pub(crate) fn check_target(target: &RecoveryTarget) -> Result<()> {
    if let Some(route) = ROUTED.get() {
        route.binding.check_target(target)?;
    }
    Ok(())
}

pub(crate) fn forward_existing(
    destination: Option<Destination<'_>>,
    detached: bool,
    current: impl FnOnce() -> Result<Vec<String>>,
) -> Result<bool> {
    if let Some(route) = ROUTED.get() {
        route.binding.validate(destination)?;
        return Ok(false);
    }
    let Some(destination) = destination else {
        return Ok(false);
    };
    let others = other_runtimes();
    let registered = others.iter().any(|runtime| runtime.registration.is_some());
    if !destination.needs_lookup(registered, current)? {
        return Ok(false);
    }
    Catalog::scan(others, matches!(destination, Destination::Saved(_)))
        .forward(destination, detached)
}

impl Destination<'_> {
    fn needs_lookup(
        self,
        registered: bool,
        current: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<bool> {
        let Self::Running(name) = self else {
            return Ok(true);
        };
        // A volatile session may share its name with another build. Only
        // look elsewhere if the invoking build confirms it has no match.
        Ok(registered && !current()?.iter().any(|n| n == name))
    }
}

struct Runtime {
    dir: PathBuf,
    build: String,
    registration: Option<Registration>,
    _lease: File,
}

impl Runtime {
    fn forward(&self, binding: Binding, detached: bool) -> Result<()> {
        verify_private_directory(&self.dir)?;
        let manifest = runtime_hashes(
            &read_bytes(&self.dir.join(MANIFEST), 4096)?,
            &self.build,
            true,
        )?;
        let _files = FILES
            .into_iter()
            .chain(manifest.contains_key(LEGACY_VIEW).then_some(LEGACY_VIEW))
            .map(|name| checked_file(&self.dir.join(name), &manifest[name], None))
            .collect::<Result<Vec<_>>>()?;
        let mut command = Command::new(self.dir.join(FILES[0]));
        command
            .args(["session", "__generation"])
            .arg(serde_json::to_string(&binding)?)
            .args(std::env::args_os().skip(2));
        if detached {
            // Do not let the forwarded generation inherit the launcher's
            // startup-notification pipe or block the detached handoff.
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("start the matching laztty client")?;
            return Ok(());
        }
        let status = command
            .status()
            .context("start the matching laztty client")?;
        ensure!(
            status.success(),
            "matching laztty client exited with {status}"
        );
        Ok(())
    }

    fn running(&self) -> Result<Vec<String>> {
        let Some(entry) = &self.registration else {
            return Ok(Vec::new());
        };
        if entry.owner.ensure_exited().is_ok() {
            return Ok(Vec::new());
        }
        let endpoint = Endpoint::new(Identity::current()?, self.build.clone(), Scope::Logon)?;
        ensure!(
            entry.owner.endpoint == endpoint.name && entry.owner.build == self.build,
            "unexpected generation endpoint"
        );
        let pipe = endpoint.open()?;
        ensure!(
            endpoint.server(&pipe)? == entry.owner.pid,
            "generation process changed"
        );
        probe(pipe, entry)
    }
}

fn probe(mut pipe: crate::session_pipe::Pipe, entry: &Registration) -> Result<Vec<String>> {
    let cancel = pipe.clone();
    let (done, wait) = mpsc::channel::<()>();
    thread::Builder::new()
        .name("generation probe".into())
        .spawn(move || {
            if matches!(
                wait.recv_timeout(Duration::from_secs(3)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                cancel.cancel();
            }
        })?;
    let result = list(&mut pipe, entry);
    drop(done);
    result
}

pub(super) fn list(
    pipe: &mut (impl io::Read + io::Write),
    entry: &Registration,
) -> Result<Vec<String>> {
    wire::write(
        pipe,
        &Request::Hello {
            version: entry.wire,
            build: entry.owner.build.clone(),
            large_views: false,
            binary_wire: false,
            workspace_recovery: false,
            program_resume: false,
        },
    )?;
    let Reply::Hello {
        version,
        build,
        instance,
        server_pid,
        ..
    } = wire::read(pipe)?
    else {
        anyhow::bail!("unexpected generation handshake");
    };
    ensure!(
        version == entry.wire
            && build == entry.owner.build
            && instance == entry.owner.instance
            && server_pid == entry.owner.pid,
        "generation identity changed"
    );
    wire::write(pipe, &Request::List)?;
    let Reply::Sessions(names) = wire::read(pipe)? else {
        anyhow::bail!("unexpected generation list response");
    };
    Ok(names)
}

// Ordinary launches need not enumerate or attach to prior generations.
// Use the same registry and per-runtime locks as discovery during cleanup.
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
        let path = self.instance_file(&dir);
        let registration = if path.try_exists()? {
            Some(serde_json::from_slice(&read_bytes(&path, 4096)?)?)
        } else {
            None
        };
        Ok(Some(Runtime {
            _lease: pin(&dir)?,
            dir,
            build,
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

pub(crate) struct Catalog {
    routes: Vec<(Runtime, Vec<String>, Vec<RecoveryEntry>)>,
}

fn other_runtimes() -> Vec<Runtime> {
    Registry::discover().unwrap_or_else(|error| {
        tracing::warn!("other session generations unavailable: {error:#}");
        Vec::new()
    })
}

impl Catalog {
    pub(crate) fn load(saved: bool) -> Self {
        Self::scan(other_runtimes(), saved)
    }

    fn scan(runtimes: Vec<Runtime>, saved: bool) -> Self {
        let mut routes = Vec::new();
        for runtime in runtimes {
            let items = if saved {
                Store::local(&runtime.build, "inventory")
                    .and_then(|store| store.list_recoverable())
                    .map(|entries| (Vec::new(), entries))
            } else {
                runtime.running().map(|names| (names, Vec::new()))
            };
            match items {
                Ok((names, entries)) => routes.push((runtime, names, entries)),
                Err(error) => tracing::warn!("generation {} unavailable: {error:#}", runtime.build),
            }
        }
        Self { routes }
    }

    pub(crate) fn merge_names(self, current: &mut Vec<String>) {
        current.extend(self.routes.into_iter().flat_map(|(_, names, _)| names));
        current.sort_unstable();
        current.dedup();
    }

    pub(crate) fn entries(self) -> impl Iterator<Item = RecoveryEntry> {
        self.routes.into_iter().flat_map(|(_, _, entries)| entries)
    }

    fn select(self, destination: Destination<'_>) -> Result<Option<(Runtime, Binding)>> {
        let mut matches = self
            .routes
            .into_iter()
            .filter_map(|(runtime, names, entries)| {
                let binding = match destination {
                    Destination::Running(name) if names.iter().any(|n| n == name) => {
                        Binding::Running(runtime.registration.as_ref()?.owner.instance.clone())
                    }
                    Destination::Running(_) => return None,
                    Destination::Saved(name) => {
                        Binding::Saved(entries.into_iter().find(|e| e.target.name == name)?.target)
                    }
                };
                Some((runtime, binding))
            });
        let selected = matches.next();
        ensure!(matches.next().is_none(), "ambiguous session generation");
        Ok(selected)
    }

    fn forward(self, destination: Destination<'_>, detached: bool) -> Result<bool> {
        let Some((runtime, binding)) = self.select(destination)? else {
            return Ok(false);
        };
        runtime.forward(binding, detached)?;
        Ok(true)
    }
}
