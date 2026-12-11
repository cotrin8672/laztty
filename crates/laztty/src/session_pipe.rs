//! Authenticated local transport for the session server.

mod build;
mod identity;
mod io_pipe;
mod launch;
#[cfg(test)]
mod tests;

pub(crate) use build::build_id;
pub(crate) use io_pipe::Pipe;

use anyhow::{Context, Result};
use identity::Identity;
use laztty_surface::windows_security::{SecurityDescriptor, checked};
use std::{
    fs::OpenOptions,
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, IntoRawHandle},
    },
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tokio::net::windows::named_pipe::ServerOptions;
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED,
    },
    Storage::FileSystem::{
        FILE_FLAG_OVERLAPPED, FILE_READ_DATA, FILE_WRITE_DATA, SECURITY_IDENTIFICATION, SYNCHRONIZE,
    },
    System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, WaitNamedPipeW},
};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    #[default]
    Logon,
    SshShare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Owner,
    Guest,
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
        // Hashing the SID tuple keeps the path below Windows's pipe-name limit,
        // including when the user SID has many subauthorities.
        let identity_key = identity.pipe_scope(scope)?;
        let prefix = match scope {
            Scope::Logon => "laztty-session",
            Scope::SshShare => "laztty-session-ssh",
        };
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
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            // The server may identify this client, but must not impersonate it.
            .security_qos_flags(SECURITY_IDENTIFICATION);
        if self.scope == Scope::SshShare {
            // GENERIC_WRITE would grant FILE_CREATE_PIPE_INSTANCE as well.
            options.access_mode(FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE);
        }
        let file = options.open(&self.name)?;
        // SAFETY: `file` was opened for overlapped I/O and its handle ownership is transferred once.
        unsafe { Pipe::from_client(runtime, file.into_raw_handle()) }
    }

    fn create(&self, security: &SecurityDescriptor, first: bool) -> io::Result<Pipe> {
        let (runtime, _entered) = io_pipe::enter()?;
        let mut attributes = security.attributes();
        // SAFETY: `security` and its `SECURITY_ATTRIBUTES` outlive `create_with_security_attributes_raw`.
        let pipe = unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(
                    &self.name,
                    std::ptr::from_mut(&mut attributes).cast(),
                )?
        };
        Ok(Pipe::from_server(runtime, pipe))
    }

    fn server(&self, pipe: &Pipe) -> Result<()> {
        let mut pid = 0;
        // SAFETY: `pipe` is a live named pipe handle and `pid` is a valid out-pointer.
        checked(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })
            .context("identify the session server")?;
        self.identity.check_peer(pid, self.scope, &self.build)?;
        Ok(())
    }

    fn client(&self, pipe: &Pipe) -> Result<(Access, u32)> {
        let mut pid = 0;
        // SAFETY: `pipe` is a live named pipe handle and `pid` is a valid out-pointer.
        checked(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) })
            .context("identify the session client")?;
        let access = self.identity.check_peer(pid, self.scope, &self.build)?;
        Ok((access, pid))
    }
}

pub(crate) fn connect(scope: Scope, start: bool) -> Result<Pipe> {
    let endpoint = Endpoint::current(scope)?;
    let deadline = Instant::now() + START_TIMEOUT;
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
                    Scope::Logon => "the local session server is not running",
                    Scope::SshShare => "no SSH-shared session server for this laztty build and Windows user/integrity level",
                });
            }
            if launched.is_none() {
                match launch::start(scope) {
                    Ok(child) => launched = Some(child),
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
            if let Some(code) = launched.as_ref().and_then(launch::exit_code) {
                anyhow::bail!(
                    "the local session server exited with code {code} before opening its pipe"
                );
            }
            anyhow::bail!("timed out waiting for the local session pipe");
        }
    }
}

pub(crate) fn listen(
    scope: Scope,
    accept: impl Fn(Pipe, Access, u32) + Send + Sync + 'static,
) -> Result<()> {
    let endpoint = Endpoint::current(scope)?;
    let security = endpoint.identity.security(scope)?;
    let mut pending = match endpoint.create(&security, true) {
        Ok(pipe) => pipe,
        Err(error) => {
            if win_error(&error, ERROR_ACCESS_DENIED)
                && let Ok(pipe) = endpoint.open()
            {
                endpoint
                    .server(&pipe)
                    .context("authenticate the existing session server")?;
                return Ok(());
            }
            return Err(error).context("reserve the first local session pipe instance");
        }
    };
    let accept = Arc::new(accept);
    loop {
        let connected = connected(&pending).context("accept a local session connection")?;
        // Reserve the next instance before dropping or transferring this one.
        // Otherwise a disconnect could briefly allow another server to start.
        let next = loop {
            match endpoint.create(&security, false) {
                Ok(pipe) => break pipe,
                Err(error) if win_error(&error, ERROR_PIPE_BUSY) => thread::sleep(RETRY_DELAY),
                Err(error) => return Err(error).context("prepare the next local session pipe"),
            }
        };
        if connected && let Ok((access, peer_pid)) = endpoint.client(&pending) {
            let accept = Arc::clone(&accept);
            if let Err(error) = thread::Builder::new()
                .name("laztty-session-client".to_owned())
                .spawn(move || accept(pending, access, peer_pid))
            {
                eprintln!("laztty: start a session connection: {error}");
            }
        }
        pending = next;
    }
}

fn connected(pipe: &Pipe) -> io::Result<bool> {
    match pipe.accept() {
        Ok(()) => Ok(true),
        Err(error) if win_error(&error, ERROR_PIPE_CONNECTED) => Ok(true),
        Err(error) if win_error(&error, ERROR_NO_DATA) => Ok(false),
        Err(error) => Err(error),
    }
}

fn win_error(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}
