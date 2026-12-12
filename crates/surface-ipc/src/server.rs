use super::{
    CellRect, CellSize, MAX_EVENT, MAX_OPEN_LINE, PIPE_ENV, PROTOCOL_VERSION, PipeReply,
    PipeRequest, SocketHost, TOKEN_ENV, WebviewEvent, security, socket,
};
use anyhow::{Context, Result, anyhow, ensure};
use laztty_win_ipc::framing::{constant_time_eq, read_line_bounded, write_line as ipc_write_line};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, BufReader},
    net::windows::named_pipe::NamedPipeServer,
    runtime::{Builder, Handle, Runtime},
    sync::oneshot,
    task::JoinSet,
    time::timeout,
};

pub(super) const MAX_CLIENTS: usize = 16;
pub(super) const HANDSHAKE: Duration = Duration::from_secs(10);
type Response = std::result::Result<Value, String>;
pub(super) type Emit = Arc<dyn Fn(ServerEvent) + Send + Sync>;

fn shared_runtime() -> Result<&'static Runtime> {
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

pub struct Responder(oneshot::Sender<Response>);
impl Responder {
    pub fn complete(self, result: Response) {
        let _ = self.0.send(result);
    }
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
    Open {
        owner: u64,
        html: PathBuf,
        size: CellSize,
        ticket: String,
        ready: AnchorReady,
        reply: Responder,
    },
    Registered {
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
        rect: CellRect,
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
    socket_host: Option<SocketHost>,
    stop: Option<oneshot::Sender<()>>,
    stop_socket: Option<oneshot::Sender<socket::Shutdown>>,
    done: Option<mpsc::Receiver<()>>,
}

impl SurfaceServer {
    pub fn start(emit: impl Fn(ServerEvent) + Send + Sync + 'static) -> Result<Self> {
        let runtime = shared_runtime()?;
        let _entered = runtime.enter();
        let (path, token) = security::credentials()?;
        let (stop, stopped) = oneshot::channel();
        let (stop_socket, socket_stopped) = oneshot::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let credential: Arc<str> = Arc::from(token.as_str());
        let emit: Emit = Arc::new(emit);
        let socket = socket::Endpoint::bind(emit.clone())
            .map_err(|error| tracing::warn!("Orzma socket unavailable: {error:#}"))
            .ok();
        let mut child_env = vec![(PIPE_ENV.into(), path.clone()), (TOKEN_ENV.into(), token)];
        let socket_host = socket.as_ref().map(|socket| {
            child_env.extend(socket.child_env());
            socket.host().clone()
        });
        let acl = security::UserOnly::new()?;
        let first = acl.listen(&path, true)?;
        runtime.spawn(async move {
            let owners = AtomicU64::new(0);
            let (result, ()) = tokio::join!(
                serve(
                    &path,
                    &acl,
                    first,
                    credential,
                    emit.clone(),
                    &owners,
                    stopped,
                ),
                socket::serve(socket, emit, &owners, socket_stopped),
            );
            if let Err(error) = result {
                tracing::warn!("surface IPC stopped: {error:#}");
            }
            let _ = done_tx.send(());
        });
        Ok(Self {
            child_env,
            socket_host,
            stop: Some(stop),
            stop_socket: Some(stop_socket),
            done: Some(done_rx),
        })
    }

    pub fn child_env(&self) -> Vec<(String, String)> {
        self.child_env.clone()
    }

    pub fn socket_host(&self) -> Option<&SocketHost> {
        self.socket_host.as_ref()
    }

    /// Revoke the pane while allowing its already connected Orzma clients
    /// to receive teardown notices and `owner_gone` on later registration.
    pub fn pane_closed(&mut self) {
        let Some(host) = &self.socket_host else {
            return;
        };
        if let Err(error) = host.pane_closed() {
            tracing::warn!("close Orzma pane: {error:#}");
        }
        self.stop(socket::Shutdown::FinishClients);
        // The spawned task exits when the last retired connection closes.
        let _ = self.done.take();
    }

    fn stop(&mut self, shutdown: socket::Shutdown) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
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

async fn serve(
    path: &str,
    acl: &security::UserOnly,
    mut listener: NamedPipeServer,
    token: Arc<str>,
    emit: Emit,
    owners: &AtomicU64,
    mut stopped: oneshot::Receiver<()>,
) -> Result<()> {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = clients.join_next(), if !clients.is_empty() => (),
            accepted = listener.connect(), if clients.len() < MAX_CLIENTS => {
                let connection = std::mem::replace(&mut listener, acl.listen(path, false)?);
                if accepted.is_err() { continue; }
                let owner = next_owner(owners)?;
                clients.spawn(client(connection, owner, token.clone(), emit.clone()));
            }
        }
    }
    clients.shutdown().await;
    Ok(())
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

async fn send(writer: &mut (impl AsyncWrite + Unpin), reply: &PipeReply) -> Result<()> {
    write_line(writer, serde_json::to_vec(reply)?).await
}

pub(super) async fn write_line(
    writer: &mut (impl AsyncWrite + Unpin),
    bytes: Vec<u8>,
) -> Result<()> {
    Ok(ipc_write_line(writer, bytes, HANDSHAKE).await?)
}

async fn wait_for_disconnect(reader: &mut BufReader<NamedPipeServer>) -> Result<()> {
    ensure!(
        reader.fill_buf().await?.is_empty(),
        "one open per connection"
    );
    Ok(())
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

async fn client(connection: NamedPipeServer, owner: u64, token: Arc<str>, emit: Emit) {
    let mut io = BufReader::new(connection);
    let result = request(&mut io, owner, &token, emit).await;
    if let Err(error) = result {
        // Bound application-provided error text as well as open/page messages.
        let message: String = error.to_string().chars().take(1024).collect();
        let _ = send(&mut io, &PipeReply::error(message)).await;
    }
}

async fn request(
    io: &mut BufReader<NamedPipeServer>,
    id: u64,
    token: &str,
    emit: Emit,
) -> Result<()> {
    let hello: PipeRequest = serde_json::from_slice(&timeout(HANDSHAKE, line(io, 1024)).await??)
        .map_err(|_| anyhow!("invalid hello"))?;
    let PipeRequest::Hello {
        v,
        token: supplied_token,
    } = hello
    else {
        anyhow::bail!("authentication or version mismatch");
    };
    ensure!(
        v == PROTOCOL_VERSION && authenticated(&supplied_token, token),
        "authentication or version mismatch"
    );
    send(io, &PipeReply::Ack).await?;
    let open: PipeRequest =
        serde_json::from_slice(&timeout(HANDSHAKE, line(io, MAX_OPEN_LINE)).await??)
            .map_err(|_| anyhow!("invalid open request"))?;
    let (html, size) = open.validate_open()?;
    let html = html.to_path_buf();
    let ticket = security::anchor_ticket()?;
    let (ready, registered) = oneshot::channel();
    let (reply, response) = oneshot::channel();
    let owner = Owner { id, emit };
    (owner.emit)(ServerEvent::Open {
        owner: id,
        html,
        size,
        ticket: ticket.clone(),
        ready: AnchorReady(ready),
        reply: Responder(reply),
    });
    let ready = tokio::select! {
        biased;
        disconnected = wait_for_disconnect(io) => return disconnected,
        ready = timeout(HANDSHAKE, registered) => ready,
    };
    ready
        .context("timed out preparing the inline surface")?
        .context("surface was closed before placement")?
        .map_err(anyhow::Error::msg)?;
    send(io, &PipeReply::Ready { ticket }).await?;

    tokio::select! {
        biased;
        disconnected = wait_for_disconnect(io) => disconnected,
        result = response => {
            let event = result.context("surface was closed")?.map_err(anyhow::Error::msg)?;
            ensure!(serde_json::to_vec(&event)?.len() <= MAX_EVENT, "page event exceeds 64 KiB");
            send(io, &PipeReply::Event { event }).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ORZMA_SOCK_ENV;
    use std::{
        fs::OpenOptions,
        io::{BufRead, BufReader as StdBufReader, Write},
        path::Path,
    };

    fn env_value(server: &SurfaceServer, name: &str) -> String {
        server
            .child_env()
            .into_iter()
            .find(|(key, _)| key == name)
            .unwrap()
            .1
    }

    #[test]
    fn multiple_servers_share_runtime_and_clean_up_independently_on_drop() {
        let first = SurfaceServer::start(|_| {}).unwrap();
        let second = SurfaceServer::start(|_| {}).unwrap();

        let first_sock = PathBuf::from(env_value(&first, ORZMA_SOCK_ENV));
        let second_sock = PathBuf::from(env_value(&second, ORZMA_SOCK_ENV));
        assert!(first_sock.exists());
        assert!(second_sock.exists());

        // Handshake with both servers concurrently on the shared runtime.
        for server in [&first, &second] {
            let mut pipe = StdBufReader::new(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(env_value(server, PIPE_ENV))
                    .unwrap(),
            );
            let hello = PipeRequest::hello(env_value(server, TOKEN_ENV));
            writeln!(pipe.get_mut(), "{}", serde_json::to_string(&hello).unwrap()).unwrap();
            let mut reply_line = String::new();
            pipe.read_line(&mut reply_line).unwrap();
            assert_eq!(
                serde_json::from_str::<PipeReply>(&reply_line).unwrap(),
                PipeReply::Ack
            );
        }

        // Dropping the first server removes its socket while keeping the second alive.
        drop(first);
        assert!(!Path::new(&first_sock).exists());
        assert!(Path::new(&second_sock).exists());

        drop(second);
        assert!(!Path::new(&second_sock).exists());
    }
}
