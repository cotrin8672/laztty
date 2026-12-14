use super::{
    CellSize, PlacementReady, SocketHost, SurfaceMountLayout, SurfaceUpdateSpec, WebviewEvent,
    socket,
};
use anyhow::{Result, anyhow};
use laztty_win_ipc::framing::{constant_time_eq, read_line_bounded, write_line as ipc_write_line};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    runtime::{Builder, Handle, Runtime},
    sync::oneshot,
};

pub(super) const MAX_CLIENTS: usize = 16;
pub(super) const HANDSHAKE: Duration = Duration::from_secs(10);
pub(super) type Emit = Arc<dyn Fn(ServerEvent) + Send + Sync>;

pub fn shared_runtime() -> Result<&'static Runtime> {
    static RUNTIME: OnceLock<std::result::Result<Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("surface-ipc")
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| anyhow!("start shared surface IPC runtime: {error}"))
}

pub struct AnchorReady(pub(super) oneshot::Sender<Result<(), String>>);
impl AnchorReady {
    /// Whether the client stopped waiting for this request.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Acknowledge that the owning pane has accepted the registration.
    pub fn complete(self, result: Result<(), String>) {
        let _ = self.0.send(result);
    }
}

pub enum ServerEvent {
    Registered {
        interactive: bool,
        owner: u64,
        handle: String,
        instance: String,
        directory: Option<cap_std::fs::Dir>,
        ready: AnchorReady,
    },
    NewInstance {
        owner: u64,
        handle: String,
        instance: String,
        ready: AnchorReady,
    },
    Mount {
        owner: u64,
        instance: String,
        size: CellSize,
        layout: SurfaceMountLayout,
        ready: Option<PlacementReady>,
    },
    Update {
        owner: u64,
        instance: String,
        update: SurfaceUpdateSpec,
        ready: PlacementReady,
    },
    Unmount {
        owner: u64,
        instance: String,
    },
    Unregister {
        owner: u64,
        handle: String,
    },
    Webview(WebviewEvent<()>),
    RemovePlacements {
        instances: Vec<String>,
    },
    SelectPane,
    Disconnected {
        owner: u64,
    },
}

pub struct SurfaceServer {
    child_env: Vec<(String, String)>,
    socket_host: SocketHost,
    stop_socket: Option<oneshot::Sender<socket::Shutdown>>,
    done: Option<mpsc::Receiver<()>>,
}

impl SurfaceServer {
    pub fn start(emit: impl Fn(ServerEvent) + Send + Sync + 'static) -> Result<Self> {
        let runtime = shared_runtime()?;
        let _entered = runtime.enter();
        let (stop_socket, socket_stopped) = oneshot::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let emit: Emit = Arc::new(emit);
        let socket = socket::Endpoint::bind(emit.clone())?;
        let child_env = socket.child_env().into();
        let socket_host = socket.host().clone();
        runtime.spawn(async move {
            let owners = AtomicU64::new(0);
            if let Err(error) = socket.accept(emit, &owners, socket_stopped).await {
                tracing::warn!("Orzma socket stopped: {error:#}");
            }
            let _ = done_tx.send(());
        });
        Ok(Self {
            child_env,
            socket_host,
            stop_socket: Some(stop_socket),
            done: Some(done_rx),
        })
    }

    pub fn child_env(&self) -> Vec<(String, String)> {
        self.child_env.clone()
    }

    pub fn socket_host(&self) -> Option<&SocketHost> {
        Some(&self.socket_host)
    }

    /// Revoke the pane while allowing its already connected Orzma clients
    /// to receive teardown notices and `owner_gone` on later registration.
    pub fn pane_closed(&mut self) {
        if let Err(error) = self.socket_host.pane_closed() {
            tracing::warn!("close Orzma pane: {error:#}");
        }
        self.stop(socket::Shutdown::FinishClients);
        // The spawned task exits when the last retired connection closes.
        let _ = self.done.take();
    }

    fn stop(&mut self, shutdown: socket::Shutdown) {
        if let Some(stop) = self.stop_socket.take() {
            let _ = stop.send(shutdown);
        }
    }
}

impl Drop for SurfaceServer {
    fn drop(&mut self) {
        self.stop(socket::Shutdown::Stop);
        if let Some(done) = self.done.take()
            && Handle::try_current().is_err()
        {
            let _ = done.recv();
        }
    }
}

pub(super) fn next_owner(owners: &AtomicU64) -> Result<u64> {
    owners
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |owner| {
            owner.checked_add(1)
        })
        .map(|owner| owner + 1)
        .map_err(|_| anyhow!("surface owner IDs exhausted"))
}

pub(super) async fn line(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> Result<Vec<u8>> {
    Ok(read_line_bounded(reader, limit).await?)
}

pub(super) async fn write_line(
    writer: &mut (impl AsyncWrite + Unpin),
    bytes: Vec<u8>,
) -> Result<()> {
    Ok(ipc_write_line(writer, bytes, HANDSHAKE).await?)
}

pub(super) struct Owner {
    pub id: u64,
    pub emit: Emit,
}
impl Drop for Owner {
    fn drop(&mut self) {
        (self.emit)(ServerEvent::Disconnected { owner: self.id });
    }
}

pub(super) fn authenticated(supplied: &str, expected: &str) -> bool {
    constant_time_eq(supplied, expected)
}
