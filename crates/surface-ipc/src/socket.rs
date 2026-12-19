use super::{
    LAZTTY_ORZMA_EXT_ENV, LAZTTY_ORZMA_EXT_SOCK_ENV, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV,
    PlacementReady, ServerEvent, SocketHost, WebviewAsset,
    ext::{LazttyResult, Request},
    security::{create_socket_directory, random_bytes},
    server::{self, AnchorReady, Emit, HANDSHAKE, MAX_CLIENTS, Owner},
};
use anyhow::{Context, Result};
use cap_std::{ambient_authority, fs::Dir};
use crossbeam_channel::{Sender, bounded};
use data_encoding::HEXLOWER;
use orzma_webview_host::{
    control_socket::{ConnectionId, ControlEvent},
    host::{HostOutput, ValidatedRegistration},
    protocol::{ClientMsg, RegisterKind, ServerMsg},
};
use std::{
    fs,
    future::pending,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicU64},
};
use tokio::{
    io::{AsyncBufRead, BufReader},
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};
use uds_compat::{UnixListener, UnixStream};
use url::Url;

const MAX_HELLO: usize = 4 * 1024;
const MAX_REQUEST: usize = 32 * 1024 * 1024;
const MAX_PENDING: usize = 32;
const INCOMING_QUEUE: usize = 8;
const OUTGOING_QUEUE: usize = 32;

struct OutgoingLine {
    bytes: Vec<u8>,
    close_after: bool,
}

pub(super) enum Shutdown {
    Stop,
    FinishClients,
}

#[derive(Clone)]
pub(super) struct SocketClient {
    outgoing: mpsc::Sender<OutgoingLine>,
    overflow: Arc<Notify>,
}

impl SocketClient {
    async fn send_reply(&self, reply: ServerMsg, close_after: bool) -> Result<()> {
        self.outgoing
            .send(OutgoingLine {
                bytes: serde_json::to_vec(&reply)?,
                close_after,
            })
            .await?;
        Ok(())
    }

    async fn send_result(&self, reply: LazttyResult, result: Result<(), String>) -> Result<()> {
        self.outgoing
            .send(OutgoingLine {
                bytes: reply.encode(result)?,
                close_after: false,
            })
            .await?;
        Ok(())
    }

    pub(super) fn push(&self, bytes: Vec<u8>) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.outgoing.try_send(OutgoingLine {
            bytes,
            close_after: false,
        }) {
            self.overflow.notify_one();
        }
    }
}

struct SocketPath(PathBuf);

impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        if let Some(directory) = self.0.parent() {
            let _ = fs::remove_dir(directory);
        }
    }
}

pub(super) struct Endpoint {
    listener: UnixListener,
    path: SocketPath,
    token: Arc<str>,
    host: SocketHost,
}

impl Endpoint {
    pub fn bind(emit: Emit) -> Result<Self> {
        let directory = std::path::absolute(std::env::temp_dir())?
            .join(format!("laztty-{}", HEXLOWER.encode(&random_bytes::<8>()?)));
        let path = directory.join("s.sock");
        uds_windows::from_path(&path).context("temporary directory cannot hold an AF_UNIX path")?;
        create_socket_directory(&directory).context("create private socket directory")?;
        let path = SocketPath(path);
        let listener = UnixListener::bind(&path.0).context("bind Windows AF_UNIX socket")?;
        let (host, token) = SocketHost::new(&path.0, emit)?;
        Ok(Self {
            listener,
            path,
            token: token.into(),
            host,
        })
    }

    pub fn child_env(&self) -> [(String, String); 4] {
        [
            (ORZMA_SOCK_ENV.into(), self.path.0.to_string_lossy().into()),
            (ORZMA_TOKEN_ENV.into(), self.token.to_string()),
            (
                LAZTTY_ORZMA_EXT_ENV.into(),
                "offset1,zindex1,viewport1,relative1,update1".into(),
            ),
            (
                LAZTTY_ORZMA_EXT_SOCK_ENV.into(),
                self.path.0.to_string_lossy().into(),
            ),
        ]
    }

    pub fn host(&self) -> &SocketHost {
        &self.host
    }

    pub(super) async fn accept(
        self,
        emit: Emit,
        owners: &AtomicU64,
        mut stopped: oneshot::Receiver<Shutdown>,
    ) -> Result<()> {
        let mut clients = JoinSet::new();
        let shutdown = loop {
            tokio::select! {
                biased;
                shutdown = &mut stopped => break shutdown.unwrap_or(Shutdown::Stop),
                _ = clients.join_next(), if !clients.is_empty() => (),
                accepted = self.listener.accept(), if clients.len() < MAX_CLIENTS => {
                    let (stream, _) = accepted.context("accept Windows AF_UNIX client")?;
                    let owner = server::next_owner(owners)?;
                    clients.spawn(serve_client(stream, owner, self.token.clone(), emit.clone(), self.host.clone()));
                }
            }
        };
        drop(self);
        match shutdown {
            Shutdown::Stop => clients.shutdown().await,
            Shutdown::FinishClients => while clients.join_next().await.is_some() {},
        }
        Ok(())
    }
}

struct Connection {
    disconnected: watch::Sender<bool>,
    owner: Owner,
    host: SocketHost,
}

impl Connection {
    fn id(&self) -> ConnectionId {
        ConnectionId::new(self.owner.id)
    }

    fn request(
        &self,
        event: impl FnOnce(Sender<ServerMsg>) -> ControlEvent,
    ) -> Result<(ServerMsg, HostOutput<()>)> {
        let (reply, answer) = bounded(1);
        let output = self.host.control(event(reply))?;
        Ok((answer.try_recv().context("reply from Orzma state")?, output))
    }

    async fn await_pane(
        &self,
        event: impl FnOnce(AnchorReady) -> ServerEvent,
    ) -> Result<std::result::Result<(), String>> {
        let (ready, accepted) = oneshot::channel();
        (self.owner.emit)(event(AnchorReady(ready)));
        tokio::select! {
            biased;
            _ = self.host.wait_for_pane_close() => Ok(Err("owner_gone".into())),
            ready = timeout(HANDSHAKE, accepted) => Ok(ready??),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.disconnected.send_replace(true);
        self.host.disconnected(self.owner.id);
    }
}

async fn serve_client(stream: UnixStream, id: u64, token: Arc<str>, emit: Emit, host: SocketHost) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let Ok(Ok(first)) = timeout(HANDSHAKE, server::line(&mut reader, MAX_HELLO)).await else {
        return;
    };
    let Ok(ClientMsg::Hello { token: supplied }) = serde_json::from_slice(&first) else {
        return;
    };
    if !server::authenticated(&supplied, &token) {
        return;
    }

    let (outgoing, mut messages) = mpsc::channel(OUTGOING_QUEUE);
    let overflow = Arc::new(Notify::new());
    let client = SocketClient {
        outgoing,
        overflow: overflow.clone(),
    };
    if !matches!(host.hello(id, supplied, client.clone()), Ok(true)) {
        return;
    }
    let connection = Connection {
        disconnected: watch::channel(false).0,
        owner: Owner { id, emit },
        host,
    };
    let (incoming, requests) = mpsc::channel(INCOMING_QUEUE);
    let write = async {
        while let Some(OutgoingLine { bytes, close_after }) = messages.recv().await {
            server::write_line(&mut writer, bytes).await?;
            if close_after {
                break;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        _ = read_requests(&mut reader, incoming) => (),
        _ = process(requests, &connection, &client) => (),
        _ = write => (),
        _ = overflow.notified() => (),
    }
}

async fn read_requests(
    reader: &mut (impl AsyncBufRead + Unpin),
    incoming: mpsc::Sender<Request>,
) -> Result<()> {
    loop {
        let bytes = server::line(reader, MAX_REQUEST).await?;
        tokio::task::consume_budget().await;
        if let Some(request) = Request::parse(&bytes) {
            incoming.send(request).await?;
        }
    }
}

async fn process(
    mut requests: mpsc::Receiver<Request>,
    connection: &Connection,
    client: &SocketClient,
) -> Result<()> {
    let mut results = JoinSet::<Result<()>>::new();
    loop {
        // Always reclaim completed senders first, including when the client
        // continuously supplies more requests.
        let request = tokio::select! {
            biased;
            Some(done)=results.join_next(), if !results.is_empty()=>{ done??; continue; },
            request=requests.recv()=>match request {Some(r)=>r,None=>return Ok(())},
        };
        let request = match request {
            Request::Legacy(request) => request,
            Request::Placement(reply, action) => {
                let error = match action {
                    Err(error) => error,
                    Ok(_) if results.len() >= MAX_PENDING => "busy",
                    Ok(action) => {
                        let (ready, waiting) = PlacementReady::new(
                            connection.host.close_signal(),
                            connection.disconnected.subscribe(),
                        );
                        connection.host.placement_request(
                            connection.owner.id,
                            &reply.instance,
                            action,
                            ready,
                        )?;
                        let client = client.clone();
                        results.spawn(async move {
                            let result = waiting.wait().await?;
                            client.send_result(reply, result).await
                        });
                        continue;
                    }
                };
                client.send_result(reply, Err(error.into())).await?;
                continue;
            }
        };
        let owner = connection.id();
        let transition = match request {
            ClientMsg::Hello { .. } => continue,
            ClientMsg::Register(page) => {
                client
                    .send_reply(register(page, connection).await?, false)
                    .await?;
                continue;
            }
            ClientMsg::NewInstance { handle } => {
                let (reply, _) = connection.request(|reply| ControlEvent::NewInstance {
                    connection: owner,
                    handle: handle.clone(),
                    reply,
                })?;
                let (reply, close_after) = if let ServerMsg::Instanced { instance, .. } = &reply {
                    match connection
                        .await_pane(|ready| ServerEvent::NewInstance {
                            owner: connection.owner.id,
                            handle: handle.to_string(),
                            instance: instance.clone(),
                            ready,
                        })
                        .await?
                    {
                        Ok(()) if connection.host.pane_open() => (reply, false),
                        Ok(()) => (ServerMsg::err("owner_gone"), false),
                        Err(error) => (ServerMsg::err(error), connection.host.pane_open()),
                    }
                } else {
                    (reply, false)
                };
                client.send_reply(reply, close_after).await?;
                if close_after {
                    // A minted instance cannot be revoked on its own. Let the
                    // error flush, then disconnect and release this owner's state.
                    return pending().await;
                }
                continue;
            }
            ClientMsg::Unregister { handle } => ControlEvent::Unregister {
                connection: owner,
                handle,
            },
            ClientMsg::Mount {
                instance,
                row,
                col,
                rows,
                cols,
            } => ControlEvent::Mount {
                connection: owner,
                instance,
                row,
                col,
                rows,
                cols,
            },
            ClientMsg::Unmount { instance } => ControlEvent::Unmount {
                connection: owner,
                instance,
            },
            ClientMsg::Focus { instance } => ControlEvent::Focus {
                connection: owner,
                instance,
            },
            ClientMsg::Navigate { instance, action } => ControlEvent::Navigate {
                connection: owner,
                instance,
                action,
            },
            ClientMsg::SetForwardKeys { handle, keys } => ControlEvent::SetForwardKeys {
                connection: owner,
                handle,
                keys,
            },
            ClientMsg::Emit {
                handle,
                event,
                payload,
            } => ControlEvent::Emit {
                connection: owner,
                handle,
                event,
                payload,
            },
            ClientMsg::Reply {
                req_id,
                ok,
                value,
                error,
            } => ControlEvent::Reply {
                connection: owner,
                req_id,
                ok,
                value,
                error,
            },
        };
        let _ = connection
            .host
            .dispatch_control(transition, connection.owner.id);
    }
}

async fn register(mut page: RegisterKind, connection: &Connection) -> Result<ServerMsg> {
    if !connection.host.pane_open() {
        return Ok(ServerMsg::err("owner_gone"));
    }
    let directory = if let RegisterKind::Dir { root, entry, .. } = &mut page {
        match validate_directory(Path::new(root), Path::new(entry)) {
            Ok((canonical_root, encoded_entry, directory)) => {
                *root = canonical_root;
                *entry = encoded_entry;
                Some(directory)
            }
            Err(error) => return Ok(ServerMsg::err(error)),
        }
    } else {
        None
    };
    let interactive = match &page {
        RegisterKind::Dir { interactive, .. }
        | RegisterKind::Inline { interactive, .. }
        | RegisterKind::Url { interactive, .. } => *interactive,
    };
    let validated = match ValidatedRegistration::try_from(page) {
        Ok(validated) => validated,
        Err(error) => return Ok(ServerMsg::err(error.wire_code())),
    };
    let (reply, output) = connection.request(|reply| ControlEvent::Register {
        connection: connection.id(),
        registration: Ok(validated),
        reply,
    })?;
    if let ServerMsg::Registered {
        handle, instance, ..
    } = &reply
    {
        match connection
            .await_pane(|ready| ServerEvent::Registered {
                owner: connection.owner.id,
                handle: handle.to_string(),
                instance: instance.clone(),
                directory,
                interactive,
                ready,
            })
            .await?
        {
            Ok(()) => {
                if !connection.host.registration_ready(
                    output,
                    handle.to_string(),
                    connection.owner.id,
                )? {
                    return Ok(ServerMsg::err("owner_gone"));
                }
            }
            Err(error) => {
                let _ = connection.host.control(ControlEvent::Unregister {
                    connection: connection.id(),
                    handle: handle.clone(),
                });
                return Ok(ServerMsg::err(error));
            }
        }
    }
    Ok(reply)
}

fn validate_directory(root: &Path, entry: &Path) -> Result<(String, String, Dir), &'static str> {
    if !root.is_absolute() {
        return Err("invalid_root");
    }
    let root = root.canonicalize().map_err(|_| "invalid_root")?;
    let directory =
        Dir::open_ambient_dir(&root, ambient_authority()).map_err(|_| "invalid_root")?;
    if !WebviewAsset::is_safe_relative_path(entry) {
        return Err("unsafe_entry");
    }
    let mut url = Url::parse("orzma://entry/").map_err(|_| "internal")?;
    let mut segments = url.path_segments_mut().map_err(|_| "internal")?;
    for component in entry.components() {
        segments.push(component.as_os_str().to_str().ok_or("unsafe_entry")?);
    }
    drop(segments);
    Ok((
        root.to_str().ok_or("invalid_root")?.to_owned(),
        url.path().trim_start_matches('/').into(),
        directory,
    ))
}
