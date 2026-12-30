//! Authenticated local transport for the session server.

mod build;
pub(crate) mod cef_runtime;
pub(crate) mod generations;
pub(crate) mod handoff;
mod identity;
mod io_pipe;
mod launch;
mod save_exit;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use build::{build_id, hook_peer, role_path};
use laztty_win_ipc::package::PinnedRuntime;
pub(crate) use laztty_win_ipc::package::Role;

pub(crate) fn verify_runtime() -> Result<()> {
    build::split().map(|_| ())
}

pub(crate) use io_pipe::Pipe;
#[cfg(all(test, feature = "server"))]
pub(crate) use save_exit::issue_save_and_exit_for_test;
#[cfg(feature = "client")]
pub(crate) use save_exit::stop_generation;

use anyhow::{Context, Result};
use identity::Identity;
#[cfg(feature = "server")]
use laztty_win_ipc::{pipe::create_server, security::SecurityDescriptor};
use laztty_win_ipc::{
    pipe::open_client_overlapped,
    security::{checked, win_error},
};
#[cfg(feature = "server")]
use std::fs::File;
#[cfg(feature = "server")]
use std::sync::Arc;
use std::{
    io,
    os::windows::io::{AsRawHandle, IntoRawHandle},
    thread,
    time::{Duration, Instant},
};
#[cfg(feature = "server")]
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_NO_DATA, ERROR_PIPE_CONNECTED},
    System::Pipes::GetNamedPipeClientProcessId,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Storage::FileSystem::{FILE_READ_DATA, FILE_WRITE_DATA, SYNCHRONIZE},
    System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW},
};

pub(crate) const SERVER_SUBCOMMAND: &str = "__session-server";
pub(crate) const SERVER_DETACHED_FLAG: &str = "--detached";
pub(crate) const UNSUITABLE_JOB_EXIT: u8 = 78;
#[cfg(feature = "server")]
pub(crate) use launch::check_detached_job;
pub(crate) const SERVER_SSH_SHARE_FLAG: &str = "--ssh-share";

const START_TIMEOUT: Duration = Duration::from_secs(5);
const CHILD_START_TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_DELAY: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    #[default]
    Logon,
    SshShare,
}

impl Scope {
    pub(crate) fn environment_name(self) -> &'static str {
        match self {
            Self::Logon => "logon",
            Self::SshShare => "ssh-share",
        }
    }

    #[cfg(feature = "client")]
    pub(crate) fn from_environment_name(name: &str) -> Option<Self> {
        [Self::Logon, Self::SshShare]
            .into_iter()
            .find(|scope| scope.environment_name() == name)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ServerNotRunning {
    #[error("the local session server is not running")]
    Logon,
    #[error("no SSH-shared session server for this laztty build and Windows user/integrity level")]
    SshShare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Owner,
    Guest,
}

pub(crate) fn elevated() -> io::Result<bool> {
    laztty_win_ipc::security::ProcessToken::current()?.elevated()
}

#[cfg(feature = "client")]
pub(crate) fn can_persist() -> Result<bool> {
    Ok(Identity::current()?.can_persist())
}

#[cfg(feature = "server")]
pub(crate) fn endpoint_name(scope: Scope) -> Result<String> {
    let endpoint = Endpoint::current(scope)?;
    anyhow::ensure!(
        endpoint.identity.can_persist(),
        "workspace storage requires medium integrity"
    );
    Ok(endpoint.name)
}

enum PeerImage<'a> {
    Logon,
    Combined(&'a str),
    Split(&'a PinnedRuntime, Role),
    Signed {
        role: Role,
        generation: Option<&'a str>,
    },
}

struct Endpoint {
    name: String,
    wide_name: Vec<u16>,
    identity: Identity,
    scope: Scope,
    build: String,
}

impl Endpoint {
    fn current(scope: Scope) -> Result<Self> {
        let identity = Identity::current()?;
        Self::new(identity, build_id()?, scope)
    }

    fn new(identity: Identity, build: String, scope: Scope) -> Result<Self> {
        let prefix = match scope {
            Scope::Logon => "laztty-session",
            Scope::SshShare => "laztty-session-ssh",
        };
        Self::with_prefix(identity, build, scope, prefix)
    }

    fn with_prefix(identity: Identity, build: String, scope: Scope, prefix: &str) -> Result<Self> {
        // The existing bounded identity key also isolates control pipes.
        let identity_key = identity.pipe_scope(scope)?;
        let name = format!(r"\\.\pipe\{prefix}-{build}-{identity_key}");
        let wide_name = name.encode_utf16().chain([0]).collect();
        Ok(Self {
            name,
            wide_name,
            identity,
            scope,
            build,
        })
    }

    fn open(&self) -> io::Result<Pipe> {
        let (runtime, _entered) = io_pipe::enter()?;
        // GENERIC_WRITE would grant FILE_CREATE_PIPE_INSTANCE as well.
        let access_mode = (self.scope == Scope::SshShare)
            .then_some(FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE);
        let file = open_client_overlapped(&self.name, access_mode)?;
        // SAFETY: `file` was opened for overlapped I/O and its handle ownership is transferred once.
        unsafe { Pipe::from_client(runtime, file.into_raw_handle()) }
    }

    #[cfg(feature = "server")]
    fn create(&self, security: &SecurityDescriptor, first: bool) -> io::Result<Pipe> {
        let (runtime, _entered) = io_pipe::enter()?;
        let pipe = create_server(&self.name, security, first, None)?;
        Ok(Pipe::from_server(runtime, pipe))
    }

    fn expected(&self, role: Role) -> Result<PeerImage<'_>> {
        if let Some(package) = build::split()? {
            anyhow::ensure!(
                package.manifest().generation() == self.build,
                "wrong endpoint generation"
            );
            return Ok(PeerImage::Split(package, role));
        }
        Ok(match self.scope {
            Scope::SshShare => PeerImage::Combined(&self.build),
            Scope::Logon => PeerImage::Logon,
        })
    }

    fn server(&self, pipe: &Pipe) -> Result<u32> {
        self.authenticate_server(pipe, self.expected(Role::Server)?)
    }

    fn authenticate_server(&self, pipe: &Pipe, expected: PeerImage<'_>) -> Result<u32> {
        let mut pid = 0;
        // SAFETY: `pipe` is a live named pipe handle and `pid` is a valid out-pointer.
        checked(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })
            .context("identify the session server")?;
        self.identity.check_peer(pid, self.scope, expected)?;
        Ok(pid)
    }

    #[cfg(feature = "server")]
    fn client(&self, pipe: &Pipe) -> Result<(Access, u32, Option<Arc<File>>)> {
        self.authenticate_client(pipe, self.expected(Role::Client)?)
    }

    #[cfg(feature = "server")]
    fn authenticate_client(
        &self,
        pipe: &Pipe,
        expected: PeerImage<'_>,
    ) -> Result<(Access, u32, Option<Arc<File>>)> {
        let mut pid = 0;
        // SAFETY: `pipe` is a live named pipe handle and `pid` is a valid out-pointer.
        checked(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) })
            .context("identify the session client")?;
        let (access, image) = self.identity.check_peer(pid, self.scope, expected)?;
        Ok((access, pid, image))
    }
}

#[cfg(feature = "client")]
pub(crate) fn connect(scope: Scope, start: bool) -> Result<Pipe> {
    connect_endpoint(&Endpoint::current(scope)?, start)
}

fn connect_endpoint(endpoint: &Endpoint, start: bool) -> Result<Pipe> {
    let scope = endpoint.scope;
    let mut deadline = Instant::now() + START_TIMEOUT;
    let mut launched = None;
    loop {
        let error = match endpoint.open() {
            Ok(pipe) => {
                endpoint
                    .server(&pipe)
                    .context("authenticate the local session server")?;
                return Ok(pipe);
            }
            Err(error) => error,
        };
        if win_error(&error, ERROR_FILE_NOT_FOUND) {
            if !start {
                return Err(error).context(match scope {
                    Scope::Logon => ServerNotRunning::Logon,
                    Scope::SshShare => ServerNotRunning::SshShare,
                });
            }
            if let Some((process, _)) = &launched {
                anyhow::ensure!(
                    launch::exit_code(process) != Some(u32::from(UNSUITABLE_JOB_EXIT)),
                    "cannot verify an independent session server in the remaining Windows job; start it outside that job and reconnect"
                );
            } else {
                match launch::start(scope) {
                    Ok(child) => {
                        // Staging and hashing precede CreateProcessW. The
                        // server's own build check starts only after launch.
                        deadline = Instant::now() + CHILD_START_TIMEOUT;
                        launched = Some(child);
                    }
                    Err(error) => {
                        // Another caller can start a server between open and
                        // launch, including when this process is in a job.
                        if let Ok(pipe) = endpoint.open() {
                            endpoint
                                .server(&pipe)
                                .context("authenticate the local session server")?;
                            return Ok(pipe);
                        }
                        return Err(error);
                    }
                }
            }
            thread::sleep(RETRY_DELAY);
        } else if win_error(&error, ERROR_PIPE_BUSY) {
            // SAFETY: `endpoint.wide_name` is a valid null-terminated UTF-16 pipe name.
            unsafe { WaitNamedPipeW(endpoint.wide_name.as_ptr(), RETRY_DELAY.as_millis() as u32) };
        } else {
            return Err(error).context("open the local session pipe");
        }
        if Instant::now() >= deadline {
            if let Some(code) = launched
                .as_ref()
                .and_then(|(handle, _)| launch::exit_code(handle))
            {
                anyhow::bail!(
                    "the local session server exited with code {code} before opening its pipe"
                );
            }
            anyhow::bail!("timed out waiting for the local session pipe");
        }
    }
}

#[cfg(feature = "server")]
fn first_listener<T>(
    endpoint: &Endpoint,
    security: &SecurityDescriptor,
    register: impl FnOnce() -> Result<T>,
) -> Result<Option<(Pipe, T)>> {
    let pending = match endpoint.create(security, true) {
        Ok(pipe) => pipe,
        Err(error) => {
            if win_error(&error, ERROR_ACCESS_DENIED) {
                // A client can occupy the winner's first instance before it
                // creates the next. Wait for it without launching another server.
                connect_endpoint(endpoint, false).context("confirm the existing session server")?;
                return Ok(None);
            }
            return Err(error).context("reserve the first local session pipe instance");
        }
    };
    // A competing launcher must not overwrite the winner's registration.
    Ok(Some((pending, register()?)))
}

#[cfg(feature = "server")]
pub(crate) fn listen(
    scope: Scope,
    instance: &str,
    save_and_exit: impl Fn() -> Result<()> + Send + 'static,
    accept: impl Fn(Pipe, Access, u32) + Send + Sync + 'static,
) -> Result<()> {
    let endpoint = Endpoint::current(scope)?;
    let security = endpoint.identity.security(scope)?;
    let Some((mut pending, _registration)) = first_listener(&endpoint, &security, || {
        generations::register(&endpoint, instance)
    })?
    else {
        return Ok(());
    };
    let accept = Arc::new(accept);
    let (finished, mut stopping) = tokio::sync::watch::channel(false);
    if scope == Scope::Logon
        && build::SPLIT
        && let Err(error) = save_exit::start(&endpoint.build, finished.clone(), save_and_exit)
    {
        tracing::warn!("save and exit is unavailable: {error:#}");
    }
    loop {
        let connected = match pending.accept_until(Some(&mut stopping)) {
            Ok(false) => return Ok(()),
            result => connection_result(result.map(|_| ()))
                .context("accept a local session connection")?,
        };
        // Reserve the next instance before dropping or transferring this one.
        // Otherwise a disconnect could briefly allow another server to start.
        let next = loop {
            match endpoint.create(&security, false) {
                Ok(pipe) => break pipe,
                Err(error) if win_error(&error, ERROR_PIPE_BUSY) => thread::sleep(RETRY_DELAY),
                Err(error) => return Err(error).context("prepare the next local session pipe"),
            }
        };
        if connected && let Ok((access, peer_pid, image)) = endpoint.client(&pending) {
            let accept = Arc::clone(&accept);
            // Keep the verified image open for the connection so later ones can reuse its hash.
            if let Err(error) = thread::Builder::new()
                .name("laztty-session-client".to_owned())
                .spawn(move || {
                    let _image = image;
                    accept(pending, access, peer_pid)
                })
            {
                tracing::error!("start a session connection: {error}");
            }
        }
        pending = next;
    }
}

#[cfg(feature = "server")]
fn connected(pipe: &Pipe) -> io::Result<bool> {
    connection_result(pipe.accept())
}

#[cfg(feature = "server")]
fn connection_result(result: io::Result<()>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(error) if win_error(&error, ERROR_PIPE_CONNECTED) => Ok(true),
        Err(error) if win_error(&error, ERROR_NO_DATA) => Ok(false),
        Err(error) => Err(error),
    }
}
