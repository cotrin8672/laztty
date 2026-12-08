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
use identity::{Identity, PipeSecurity};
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
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
        SECURITY_IDENTIFICATION,
    },
    System::Pipes::{
        CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, WaitNamedPipeW,
    },
};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_millis(25);

struct Endpoint {
    name: String,
    wide_name: Vec<u16>,
    identity: Identity,
}

impl Endpoint {
    fn current() -> Result<Self> {
        let identity = Identity::current()?;
        Self::new(identity, &build_id()?)
    }

    fn new(identity: Identity, build_id: &str) -> Result<Self> {
        // Hashing the SID tuple keeps the path below Windows's pipe-name limit,
        // including when the user SID has many subauthorities.
        let scope = identity.pipe_scope()?;
        let name = format!(r"\\.\pipe\laztty-session-{build_id}-{scope}");
        let wide_name = name.encode_utf16().chain([0]).collect();
        Ok(Self {
            name,
            wide_name,
            identity,
        })
    }

    fn open(&self) -> io::Result<Pipe> {
        let (runtime, _entered) = io_pipe::enter()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            // The server may identify this client, but must not impersonate it.
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&self.name)?;
        // The handle was opened for overlapped I/O and is transferred once.
        unsafe { Pipe::from_client(runtime, file.into_raw_handle()) }
    }

    fn create(&self, security: &PipeSecurity, first: bool) -> io::Result<Pipe> {
        let (runtime, _entered) = io_pipe::enter()?;
        let mut mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let handle = unsafe {
            CreateNamedPipeW(
                self.wide_name.as_ptr(),
                mode,
                PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &security.attributes(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // The handle was created for overlapped I/O and is transferred once.
        unsafe { Pipe::from_server(runtime, handle) }
    }

    fn server(&self, pipe: &Pipe) -> Result<()> {
        let mut pid = 0;
        checked(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })
            .context("identify the session server")?;
        self.identity.check_peer(pid)
    }

    fn client(&self, pipe: &Pipe) -> Result<()> {
        let mut pid = 0;
        checked(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) })
            .context("identify the session client")?;
        self.identity.check_peer(pid)
    }
}

pub(crate) fn connect(start: bool) -> Result<Pipe> {
    let endpoint = Endpoint::current()?;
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
                return Err(error).context("the local session server is not running");
            }
            if launched.is_none() {
                match launch::start() {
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
            // Wait only briefly, then recheck the endpoint in case the server exited.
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

pub(crate) fn listen(accept: impl Fn(Pipe) + Send + Sync + 'static) -> Result<()> {
    let endpoint = Endpoint::current()?;
    let security = endpoint.identity.security()?;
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
        if connected && endpoint.client(&pending).is_ok() {
            let accept = Arc::clone(&accept);
            if let Err(error) = thread::Builder::new()
                .name("laztty-session-client".to_owned())
                .spawn(move || accept(pending))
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

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn win_error(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}
