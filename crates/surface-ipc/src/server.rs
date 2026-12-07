use super::{
    CellSize, Hello, MAX_EVENT, MAX_OPEN_LINE, Open, PIPE_ENV, PROTOCOL_VERSION, TOKEN_ENV,
    security,
};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::NamedPipeServer,
    runtime::Builder,
    sync::oneshot,
    task::JoinSet,
    time::timeout,
};

pub(super) const MAX_CLIENTS: usize = 16;
const HANDSHAKE: Duration = Duration::from_secs(10);
type Response = std::result::Result<Value, String>;
type Emit = Arc<dyn Fn(ServerEvent) + Send + Sync>;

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
    Disconnected {
        owner: u64,
    },
}

pub struct SurfaceServer {
    path: String,
    token: String,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl SurfaceServer {
    pub fn start(emit: impl Fn(ServerEvent) + Send + Sync + 'static) -> Result<Self> {
        let (path, token) = security::credentials()?;
        let (stop, stopped) = oneshot::channel();
        let (started, ready) = mpsc::channel::<Result<()>>();
        let endpoint = path.clone();
        let credential: Arc<str> = Arc::from(token.as_str());
        let emit: Emit = Arc::new(emit);
        let thread = thread::Builder::new()
            .name("surface-ipc".into())
            .spawn(move || {
                let mut started = Some(started);
                let result: Result<()> = (|| {
                    let runtime = Builder::new_current_thread().enable_all().build()?;
                    runtime.block_on(async {
                        let acl = security::UserOnly::new()?;
                        let first = acl.listen(&endpoint, true)?;
                        if started.take().unwrap().send(Ok(())).is_err() {
                            return Ok(());
                        }
                        serve(&endpoint, &acl, first, credential, emit, stopped).await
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
            path,
            token,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn child_env(&self) -> [(String, String); 2] {
        [
            (PIPE_ENV.into(), self.path.clone()),
            (TOKEN_ENV.into(), self.token.clone()),
        ]
    }
}
impl Drop for SurfaceServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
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
    mut stopped: oneshot::Receiver<()>,
) -> Result<()> {
    let mut clients = JoinSet::new();
    let mut owner = 0u64;
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = clients.join_next(), if !clients.is_empty() => (),
            accepted = listener.connect(), if clients.len() < MAX_CLIENTS => {
                let connection = std::mem::replace(&mut listener, acl.listen(path, false)?);
                if accepted.is_err() { continue; }
                owner = owner.checked_add(1).context("surface owner IDs exhausted")?;
                clients.spawn(client(connection, owner, token.clone(), emit.clone()));
            }
        }
    }
    clients.shutdown().await;
    Ok(())
}

async fn line(reader: &mut (impl AsyncBufRead + Unpin), limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let bytes = reader.fill_buf().await?;
        ensure!(!bytes.is_empty(), "connection closed before newline");
        let end = bytes.iter().position(|&b| b == b'\n');
        let n = end.unwrap_or(bytes.len());
        ensure!(out.len() + n <= limit, "message exceeds byte limit");
        out.extend_from_slice(&bytes[..n]);
        reader.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(out);
        }
    }
}

async fn send(reader: &mut BufReader<NamedPipeServer>, value: Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    timeout(HANDSHAKE, reader.get_mut().write_all(&bytes)).await??;
    Ok(())
}

async fn wait_for_disconnect(reader: &mut BufReader<NamedPipeServer>) -> Result<()> {
    ensure!(
        reader.fill_buf().await?.is_empty(),
        "one open per connection"
    );
    Ok(())
}

struct Owner {
    id: u64,
    emit: Emit,
}
impl Drop for Owner {
    fn drop(&mut self) {
        (self.emit)(ServerEvent::Disconnected { owner: self.id });
    }
}

fn authenticated(supplied: &str, expected: &str) -> bool {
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
