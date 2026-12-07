use super::{
    CellRect, CellSize, Hello, MAX_EVENT, MAX_OPEN_LINE, Open, PIPE_ENV, PROTOCOL_VERSION,
    SocketHost, TOKEN_ENV, WebviewEvent, security, socket,
};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::windows::named_pipe::NamedPipeServer,
    runtime::Builder,
    sync::oneshot,
    task::JoinSet,
    time::timeout,
};

pub(super) const MAX_CLIENTS: usize = 16;
pub(super) const HANDSHAKE: Duration = Duration::from_secs(10);
type Response = std::result::Result<Value, String>;
pub(super) type Emit = Arc<dyn Fn(ServerEvent) + Send + Sync>;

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
    thread: Option<thread::JoinHandle<()>>,
}

impl SurfaceServer {
    pub fn start(emit: impl Fn(ServerEvent) + Send + Sync + 'static) -> Result<Self> {
        let (path, token) = security::credentials()?;
        let (stop, stopped) = oneshot::channel();
        let (stop_socket, socket_stopped) = oneshot::channel();
        let (started, ready) = mpsc::channel::<Result<()>>();
        let credential: Arc<str> = Arc::from(token.as_str());
        let emit: Emit = Arc::new(emit);
        let socket = socket::Endpoint::bind(emit.clone())
            .map_err(|error| eprintln!("laztty: Orzma socket unavailable: {error:#}"))
            .ok();
        let mut child_env = vec![(PIPE_ENV.into(), path.clone()), (TOKEN_ENV.into(), token)];
        let socket_host = socket.as_ref().map(|socket| {
            child_env.extend(socket.child_env());
            socket.host().clone()
        });
        let thread = thread::Builder::new()
            .name("surface-ipc".into())
            .spawn(move || {
                let mut started = Some(started);
                let result: Result<()> = (|| {
                    let runtime = Builder::new_current_thread().enable_all().build()?;
                    runtime.block_on(async {
                        let acl = security::UserOnly::new()?;
                        let first = acl.listen(&path, true)?;
                        if started.take().unwrap().send(Ok(())).is_err() {
                            return Ok(());
                        }
                        let owners = AtomicU64::new(0);
                        let (result, ()) = tokio::join!(
                            serve(
                                &path,
                                &acl,
                                first,
                                credential,
                                emit.clone(),
                                &owners,
                                stopped
                            ),
                            socket::serve(socket, emit, &owners, socket_stopped),
                        );
                        result
                    })
                })();
                if let Err(error) = result {
                    if let Some(started) = started {
                        let _ = started.send(Err(error));
                    } else {
                        eprintln!("laztty: surface IPC stopped: {error:#}");
                    }
                }
            })?;
        ready
            .recv()
            .context("surface IPC thread stopped during startup")??;
        Ok(Self {
            child_env,
            socket_host,
            stop: Some(stop),
            stop_socket: Some(stop_socket),
            thread: Some(thread),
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
            eprintln!("laztty: close Orzma pane: {error:#}");
        }
        self.stop(socket::Shutdown::FinishClients);
        // The runtime exits when the last retired connection closes.
        let _ = self.thread.take();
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
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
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
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |owner| {
            owner.checked_add(1)
        })
        .map(|owner| owner + 1)
        .map_err(|_| anyhow!("surface owner IDs exhausted"))
}

pub(super) async fn line(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    // The byte beyond the payload limit must be its newline.
    let read = reader
        .take(limit.saturating_add(1) as u64)
        .read_until(b'\n', &mut bytes)
        .await?;
    let complete = bytes.pop() == Some(b'\n');
    ensure!(complete || read <= limit, "message exceeds byte limit");
    ensure!(complete, "connection closed before newline");
    Ok(bytes)
}

pub(super) async fn send(writer: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    write_line(writer, serde_json::to_vec(&value)?).await
}

pub(super) async fn write_line(
    writer: &mut (impl AsyncWrite + Unpin),
    mut bytes: Vec<u8>,
) -> Result<()> {
    bytes.push(b'\n');
    timeout(HANDSHAKE, writer.write_all(&bytes)).await??;
    Ok(())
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
    supplied.len() == expected.len()
        && supplied
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

async fn client(connection: NamedPipeServer, owner: u64, token: Arc<str>, emit: Emit) {
    let mut io = BufReader::new(connection);
    let result = request(&mut io, owner, &token, emit).await;
    if let Err(error) = result {
        // Bound application-provided error text as well as open/page messages.
        let message: String = error.to_string().chars().take(1024).collect();
        let _ = send(&mut io, json!({"ok":false,"error":message})).await;
    }
}

async fn request(
    io: &mut BufReader<NamedPipeServer>,
    id: u64,
    token: &str,
    emit: Emit,
) -> Result<()> {
    let hello: Hello = serde_json::from_slice(&timeout(HANDSHAKE, line(io, 1024)).await??)
        .map_err(|_| anyhow!("invalid hello"))?;
    ensure!(
        hello.v == PROTOCOL_VERSION && hello.op == "hello" && authenticated(&hello.token, token),
        "authentication or version mismatch"
    );
    send(io, json!({"ok":true})).await?;
    let open: Open = serde_json::from_slice(&timeout(HANDSHAKE, line(io, MAX_OPEN_LINE)).await??)
        .map_err(|_| anyhow!("invalid open request"))?;
    open.validate()?;
    let ticket = security::anchor_ticket()?;
    let (ready, registered) = oneshot::channel();
    let (reply, response) = oneshot::channel();
    let owner = Owner { id, emit };
    (owner.emit)(ServerEvent::Open {
        owner: id,
        html: open.html,
        size: open.size,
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
    send(io, json!({"ok":true,"ticket":ticket})).await?;

    tokio::select! {
        biased;
        disconnected = wait_for_disconnect(io) => disconnected,
        result = response => {
            let event = result.context("surface was closed")?.map_err(anyhow::Error::msg)?;
            ensure!(serde_json::to_vec(&event)?.len() <= MAX_EVENT, "page event exceeds 64 KiB");
            send(io, json!({"ok":true,"event":event})).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BufReader, line};

    #[tokio::test]
    async fn bounded_line_excludes_newline_and_preserves_pipelined_input() {
        let mut reader = BufReader::with_capacity(2, &b"abc\n\nx\n"[..]);
        assert_eq!(line(&mut reader, 3).await.unwrap(), b"abc");
        assert!(line(&mut reader, 0).await.unwrap().is_empty());
        assert_eq!(line(&mut reader, 1).await.unwrap(), b"x");
        assert_eq!(
            line(&mut &b"abcd\n"[..], 3).await.unwrap_err().to_string(),
            "message exceeds byte limit"
        );
        assert_eq!(
            line(&mut &b"abc"[..], 3).await.unwrap_err().to_string(),
            "connection closed before newline"
        );
    }
}
