use super::*;
use std::io;
#[cfg(test)]
mod tests;
use crate::{
    session_pipe::{CHILD_START_TIMEOUT, PeerImage, build},
    session_wire::{self as wire, RecoveryEntry, RecoveryTarget, Reply, Request},
};
use laztty_win_ipc::package::{PinnedRuntime, Role, SIGNATURE};
use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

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
    let route = Route {
        binding,
        _lease: compatible_lease(exe, &registry.runtime_dir())?,
    };
    slot.set(route)
        .map_err(|_| anyhow::anyhow!("nested session routing"))
}

fn compatible_lease(exe: &Path, dir: &Path) -> Result<File> {
    verify_private_directory(dir)?;
    ensure!(
        exe.canonicalize()? == dir.join(FILES[0]).canonicalize()?,
        "unexpected compatible runtime"
    );
    // The caller may exit before this GUI or helper closes.
    pin(dir)
}

pub(crate) fn generation_list(binding: &str) -> Result<()> {
    ensure!(binding.len() <= 4096, "oversized generation registration");
    let entry: Registration = serde_json::from_str(binding)?;
    ensure!(
        build::split()?.is_some(),
        "expected a signed split generation"
    );
    let _lease = {
        let exe = std::env::current_exe()?;
        let registry = Registry::open(&exe, Scope::Logon)?.context("missing compatible runtime")?;
        registered_lease(&registry, &registry.runtime_dir(), &exe, &entry)?
    };
    let endpoint = Endpoint::current(Scope::Logon)?;
    let names = list_registered(&endpoint, &entry, Endpoint::server)?;
    wire::write(&mut io::stdout().lock(), &Reply::Sessions(names))
}

fn registered_lease(
    registry: &Registry,
    dir: &Path,
    exe: &Path,
    entry: &Registration,
) -> Result<File> {
    let path = registry.instance_file(dir);
    let actual: Registration = serde_json::from_slice(&read_bytes(&path, 4096)?)?;
    ensure!(
        registry.build == entry.owner.build
            && actual.wire == entry.wire
            && actual.owner == entry.owner,
        "generation registration changed"
    );
    compatible_lease(exe, dir)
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

impl Runtime {
    fn with_client<T>(
        &self,
        pins: &'static [[u8; 32]],
        run: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        if self.split {
            let runtime = PinnedRuntime::staged(&self.dir, &self.build, pins)?;
            return run(&runtime.path(Role::Client));
        }
        verify_private_directory(&self.dir)?;
        ensure!(
            !self.dir.join(Role::Server.filename()).try_exists()?
                && !self.dir.join(SIGNATURE).try_exists()?,
            "split material in a legacy runtime directory"
        );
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
        run(&self.dir.join(FILES[0]))
    }

    fn forward(&self, binding: Binding, detached: bool) -> Result<()> {
        self.with_client(build::pins(), |path| {
            Self::forward_verified(path, binding, detached)
        })
    }

    fn forward_verified(path: &Path, binding: Binding, detached: bool) -> Result<()> {
        let mut command = Command::new(path);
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
        self.with_client(build::pins(), |path| {
            if self.split {
                return delegated_list(path, entry);
            }
            let endpoint = Endpoint::new(Identity::current()?, self.build.clone(), Scope::Logon)?;
            list_registered(&endpoint, entry, |endpoint, pipe| {
                endpoint.authenticate_server(pipe, PeerImage::Legacy(&endpoint.build))
            })
        })
    }
}

fn list_registered(
    endpoint: &Endpoint,
    entry: &Registration,
    authenticate: impl FnOnce(&Endpoint, &crate::session_pipe::Pipe) -> Result<u32>,
) -> Result<Vec<String>> {
    ensure!(
        entry.owner.endpoint == endpoint.name && entry.owner.build == endpoint.build,
        "unexpected generation endpoint"
    );
    let pipe = endpoint.open()?;
    ensure!(
        authenticate(endpoint, &pipe)? == entry.owner.pid,
        "generation process changed"
    );
    probe(pipe, entry)
}

fn delegated_list(path: &Path, entry: &Registration) -> Result<Vec<String>> {
    let mut command = Command::new(path);
    command
        .args(["session", "__generation-list"])
        .arg(serde_json::to_string(entry)?);
    child_list(&mut command)
}

fn child_list(command: &mut Command) -> Result<Vec<String>> {
    let mut child = command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start the matching laztty generation probe")?;
    let result = (|| {
        let mut output = child
            .stdout
            .take()
            .context("missing generation probe output")?;
        let (done, reply) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("generation probe reply".into())
            .spawn(move || {
                let _ = done.send(wire::read::<Reply>(&mut output));
            })?;
        let deadline = Instant::now() + CHILD_START_TIMEOUT;
        let Reply::Sessions(names) = reply.recv_timeout(CHILD_START_TIMEOUT)?? else {
            anyhow::bail!("unexpected delegated generation list");
        };
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                ensure!(
                    status.success(),
                    "matching laztty generation probe exited with {status}"
                );
                return Ok(names);
            }
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::bail!("matching laztty generation probe did not exit")
    })();
    if result.is_err() && child.kill().is_ok() {
        let _ = child.wait();
    }
    result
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
