use std::{
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, RawHandle},
    ptr,
    sync::{Arc, OnceLock},
};
use tokio::{
    io::Interest,
    net::windows::named_pipe::{NamedPipeClient, NamedPipeServer},
    runtime::{Builder, EnterGuard, Runtime},
    sync::watch,
};
use windows_sys::Win32::System::IO::CancelIoEx;

enum End {
    Client(NamedPipeClient),
    Server(NamedPipeServer),
}

impl End {
    async fn ready(&self, interest: Interest) -> io::Result<()> {
        match self {
            Self::Client(pipe) => pipe.ready(interest).await?,
            Self::Server(pipe) => pipe.ready(interest).await?,
        };
        Ok(())
    }

    fn try_read(&self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Client(pipe) => pipe.try_read(bytes),
            Self::Server(pipe) => pipe.try_read(bytes),
        }
    }

    fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Client(pipe) => pipe.try_write(bytes),
            Self::Server(pipe) => pipe.try_write(bytes),
        }
    }
}

pub(super) fn enter() -> io::Result<(&'static Runtime, EnterGuard<'static>)> {
    static RUNTIME: OnceLock<io::Result<Runtime>> = OnceLock::new();
    match RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .build()
    }) {
        Ok(runtime) => Ok((runtime, runtime.enter())),
        Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
    }
}

struct Connection {
    runtime: &'static Runtime,
    end: End,
    canceled: watch::Sender<bool>,
}

/// Clones share one overlapped Windows pipe. A reader and a writer may each
/// wait for I/O independently, and cancel wakes both on disconnect.
#[derive(Clone)]
pub(crate) struct Pipe(Arc<Connection>);

impl Pipe {
    fn new(runtime: &'static Runtime, end: End) -> Self {
        let (canceled, _) = watch::channel(false);
        Self(Arc::new(Connection {
            runtime,
            end,
            canceled,
        }))
    }

    pub(super) unsafe fn from_client(
        runtime: &'static Runtime,
        handle: RawHandle,
    ) -> io::Result<Self> {
        // The caller transfers an owned overlapped handle inside the runtime.
        let pipe = unsafe { NamedPipeClient::from_raw_handle(handle)? };
        Ok(Self::new(runtime, End::Client(pipe)))
    }

    pub(super) unsafe fn from_server(
        runtime: &'static Runtime,
        handle: RawHandle,
    ) -> io::Result<Self> {
        // The caller transfers an owned overlapped handle inside the runtime.
        let pipe = unsafe { NamedPipeServer::from_raw_handle(handle)? };
        Ok(Self::new(runtime, End::Server(pipe)))
    }

    pub(super) fn accept(&self) -> io::Result<()> {
        let End::Server(pipe) = &self.0.end else {
            return Err(io::Error::other(
                "only a server pipe can accept a connection",
            ));
        };
        self.0.runtime.block_on(pipe.connect())
    }

    pub(crate) fn cancel(&self) {
        self.0.canceled.send_replace(true);
        // Mio normally lets a submitted write drain after its pipe is dropped.
        // Cancel that kernel operation when the peer has stopped reading.
        unsafe { CancelIoEx(self.as_raw_handle(), ptr::null()) };
    }

    fn transfer(
        &self,
        interest: Interest,
        mut attempt: impl FnMut(&End) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let mut canceled = self.0.canceled.subscribe();
        let end = &self.0.end;
        self.0.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = canceled.wait_for(|canceled| *canceled) => {
                    Err(closed())
                }
                result = async {
                    loop {
                        end.ready(interest).await?;
                        // Hold the watch value through submission so CancelIoEx
                        // always runs after the last possible operation starts.
                        let canceled = self.0.canceled.borrow();
                        if *canceled {
                            break Err(closed());
                        }
                        let result = attempt(end);
                        drop(canceled);
                        match result {
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => (),
                            result => break result,
                        }
                    }
                } => result,
            }
        })
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "session pipe closed")
}

// Use the handle for peer PID queries and cancellation.
impl AsRawHandle for Pipe {
    fn as_raw_handle(&self) -> RawHandle {
        match &self.0.end {
            End::Client(pipe) => pipe.as_raw_handle(),
            End::Server(pipe) => pipe.as_raw_handle(),
        }
    }
}

impl Read for Pipe {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.transfer(Interest::READABLE, |pipe| pipe.try_read(bytes))
    }
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Mio copies the supplied bytes to an overlapped buffer. Limit the
        // copy and keep backpressure on a peer that has stopped reading.
        let bytes = &bytes[..bytes.len().min(64 * 1024)];
        if bytes.is_empty() {
            return Ok(0);
        }
        self.transfer(Interest::WRITABLE, |pipe| pipe.try_write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        // Each write is submitted by Mio without user-space buffering here.
        Ok(())
    }
}
