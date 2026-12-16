use anyhow::{Context, Result, ensure};
use laztty_surface::{MAX_EVENT, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    time::Duration,
};
use uds_windows::UnixStream;

#[derive(Deserialize)]
struct RegisterReply {
    ok: bool,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    instance: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Push {
    Compositing {
        instance: String,
        active: bool,
    },
    Event {
        handle: String,
        event: String,
        payload: Value,
    },
    #[serde(other)]
    Other,
}

pub(crate) struct WebView {
    socket: BufReader<UnixStream>,
    handle: String,
    pub(crate) instance: String,
}

impl WebView {
    pub(super) fn file(path: &Path) -> Result<Self> {
        let root = path.parent().context("missing HTML directory")?;
        let entry = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid HTML file name")?;
        Self::register(json!({"op":"register", "kind":"dir", "root":root, "entry":entry}))
    }

    pub(crate) fn inline(html: &str) -> Result<Self> {
        Self::register(json!({"op":"register", "kind":"inline", "html":html}))
    }

    fn register(request: Value) -> Result<Self> {
        let path =
            env::var_os(ORZMA_SOCK_ENV).context("no Orzma socket; run inside a laztty pane")?;
        let token = env::var(ORZMA_TOKEN_ENV).context("missing pane's Orzma token")?;
        let stream = UnixStream::connect(path).context("connect to the pane's Orzma socket")?;
        // The first compositing push waits for WebView2 startup and the GUI's
        // first projected frame, which can exceed 8s on loaded runners.
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut socket = BufReader::new(stream);
        send(socket.get_mut(), json!({"op":"hello", "token":token}))?;
        send(socket.get_mut(), request)?;
        let reply: RegisterReply = receive(&mut socket).context("register the page")?;
        ensure!(
            reply.ok,
            "register the page: {}",
            reply.error.as_deref().unwrap_or("invalid reply"),
        );
        let handle = reply.handle.context("missing page handle")?;
        let instance = reply.instance.context("missing page instance")?;
        ensure!(
            instance.len() == 32
                && instance
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "invalid page instance"
        );
        Ok(Self {
            socket,
            handle,
            instance,
        })
    }

    pub(crate) fn next_event(&mut self) -> Result<(String, Value)> {
        loop {
            // A PTY without APC passthrough must fail rather than waiting forever.
            // Once composited, leave the form alive across GUI disconnects.
            match receive(&mut self.socket)
                .context("wait for the page (requires Orzma APC support)")?
            {
                Push::Compositing { instance, active } if instance == self.instance => {
                    ensure!(active, "page closed without a result");
                    self.socket.get_ref().set_read_timeout(None)?;
                    crate::logging::webview_bootstrap(&self.instance, "cli_compositing_received");
                }
                Push::Event {
                    handle,
                    event,
                    payload,
                } if handle == self.handle => {
                    return Ok((event, payload));
                }
                _ => {}
            }
        }
    }

    pub(crate) fn emit(&mut self, event: &str, payload: &str) -> Result<()> {
        send(
            self.socket.get_mut(),
            json!({
                "op":"emit", "handle":self.handle, "event":event, "payload":payload
            }),
        )
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        // Disconnect is also authoritative if the server has already closed the socket.
        let _ = send(
            self.socket.get_mut(),
            json!({"op":"unmount", "instance":self.instance}),
        );
        let _ = send(
            self.socket.get_mut(),
            json!({"op":"unregister", "handle":self.handle}),
        );
    }
}

fn send(socket: &mut UnixStream, message: Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(&message)?;
    bytes.push(b'\n');
    socket.write_all(&bytes).context("send Orzma message")
}

fn receive<T: for<'de> Deserialize<'de>>(socket: &mut BufReader<UnixStream>) -> Result<T> {
    let mut bytes = Vec::new();
    socket
        .take((MAX_EVENT + 1024) as u64)
        .read_until(b'\n', &mut bytes)
        .context("read an Orzma message")?;
    ensure!(bytes.last() == Some(&b'\n'), "incomplete Orzma message");
    Ok(serde_json::from_slice(&bytes)?)
}
