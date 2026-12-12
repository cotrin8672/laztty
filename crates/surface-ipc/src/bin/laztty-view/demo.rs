use super::cli::{open_console, write_console_vt};
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use laztty_surface::{MAX_EVENT, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    fmt::Write as _,
    io::{self, BufRead, BufReader, Read, Write},
    thread,
    time::Duration,
};
use uds_windows::UnixStream;

const HTML: &str = include_str!("demo.html");
// Six RGB pixels arranged as equal red, green, and blue bands.
const STRIPES: &str = "\x1b_Ga=T,f=24,s=6,v=1,c=18,r=3,C=1,q=2;2kJW2kJWJ7VzJ7VzRXzkRXzk\x1b\\";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum DemoMode {
    #[default]
    All,
    Webview,
    Kgp,
}

#[derive(Parser)]
struct Args {
    #[arg(value_enum)]
    mode: DemoMode,
    #[arg(long)]
    here: bool,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum DemoRequest<'a> {
    Hello {
        token: &'a str,
    },
    Register {
        kind: &'static str,
        html: &'static str,
    },
    Emit {
        handle: &'a str,
        event: &'static str,
        payload: &'a str,
    },
}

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
enum DemoSocketEvent {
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

pub(super) fn run_args(args: impl Iterator<Item = OsString>) -> Result<()> {
    let Args { mode, here } = Args::parse_from(args);
    let console = open_console()?;
    let (view, failure) = if mode == DemoMode::Kgp {
        (None, None)
    } else {
        match WebView::register() {
            Ok(view) => (Some(view), None),
            Err(error) if here => return Err(error),
            Err(error) => (None, Some(error)),
        }
    };
    write_console_vt(
        &console,
        &layout(mode, here, view.as_ref().map(|view| view.instance.as_str())),
    )?;
    if let Some(error) = failure {
        eprintln!("WebView2 test: {error:#}");
    }
    if here {
        return view.map_or(Ok(()), WebView::run);
    }
    if let Some(view) = view {
        // The test window also accepts Enter with focus in the terminal.
        // Closing the worker releases its socket and the pane's test page.
        thread::spawn(move || {
            if let Err(error) = view.run() {
                eprintln!("WebView2 test: {error:#}");
            }
        });
    }
    io::stdin()
        .read_line(&mut String::new())
        .context("read Enter from the test window")?;
    Ok(())
}

fn layout(mode: DemoMode, here: bool, instance: Option<&str>) -> String {
    let mut text = String::from(if here { "\r\n" } else { "\x1b[2J\x1b[H" });
    text.push_str("laztty test\r\n\r\n");
    if mode != DemoMode::Webview {
        text.push_str("Kitty Graphics (expect red, green, and blue bands)\r\n  ");
        text.push_str(STRIPES);
        text.push_str("\r\n\r\n\r\n\r\n");
    }
    if mode != DemoMode::Kgp {
        text.push_str("WebView2\r\n  ");
        if let Some(instance) = instance {
            write!(text, "\x1b_Omount;n={instance},r=8,c=48\x1b\\").unwrap();
        } else {
            text.push_str("Could not register the test page.");
        }
        text.push_str("\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n");
    }
    if here {
        if instance.is_some() {
            text.push_str("Use Close on the WebView2 panel to dismiss it.\r\n");
        }
    } else {
        text.push_str("Press Enter in the terminal area to close this test window.\r\n");
    }
    text
}

struct WebView {
    socket: BufReader<UnixStream>,
    handle: String,
    instance: String,
}

impl WebView {
    fn register() -> Result<Self> {
        let path = env::var_os(ORZMA_SOCK_ENV).context("missing the pane's WebView socket")?;
        let token = env::var(ORZMA_TOKEN_ENV).context("missing the pane's WebView token")?;
        let stream = UnixStream::connect(path).context("connect to the pane's WebView socket")?;
        stream.set_read_timeout(Some(Duration::from_secs(8)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut socket = BufReader::new(stream);
        send(socket.get_mut(), &DemoRequest::Hello { token: &token })?;
        send(
            socket.get_mut(),
            &DemoRequest::Register {
                kind: "inline",
                html: HTML,
            },
        )?;
        let reply: RegisterReply =
            receive(&mut socket).context("register the WebView2 test page")?;
        ensure!(
            reply.ok,
            "register the test page: {}",
            reply.error.as_deref().unwrap_or("invalid reply"),
        );
        let handle = reply.handle.context("missing test page handle")?;
        let instance = reply.instance.context("missing test page instance")?;
        ensure!(
            instance.len() == 32
                && instance
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "invalid test page instance"
        );
        Ok(Self {
            socket,
            handle,
            instance,
        })
    }

    fn run(mut self) -> Result<()> {
        loop {
            let reply: DemoSocketEvent =
                receive(&mut self.socket).context("wait for the WebView2 test page to appear")?;
            if matches!(
                reply,
                DemoSocketEvent::Compositing {
                    ref instance,
                    active: true,
                } if instance == &self.instance
            ) {
                break;
            }
        }
        self.socket.get_ref().set_read_timeout(None)?;
        loop {
            let message: DemoSocketEvent = receive(&mut self.socket)?;
            let DemoSocketEvent::Event {
                handle,
                event,
                payload,
            } = message
            else {
                continue;
            };
            if handle != self.handle {
                continue;
            }
            match event.as_str() {
                "verify" => {
                    if let Some(text) = payload.as_str() {
                        send(
                            self.socket.get_mut(),
                            &DemoRequest::Emit {
                                handle: &self.handle,
                                event: "verified",
                                payload: text,
                            },
                        )?;
                    }
                }
                "close" => return Ok(()),
                _ => {}
            }
        }
    }
}

fn send(socket: &mut UnixStream, message: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    socket
        .write_all(&bytes)
        .context("send a WebView2 test message")
}

fn receive<T: for<'de> Deserialize<'de>>(socket: &mut BufReader<UnixStream>) -> Result<T> {
    let mut bytes = Vec::new();
    socket
        .take((MAX_EVENT + 128) as u64)
        .read_until(b'\n', &mut bytes)
        .context("read a WebView2 test message")?;
    ensure!(
        bytes.last() == Some(&b'\n'),
        "incomplete WebView2 test message"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_uses_an_output_anchor_and_keeps_here_mode_out_of_input_path() {
        let instance = "00000000000000000000000000000001";
        let here = layout(DemoMode::All, true, Some(instance));
        assert!(here.starts_with("\r\nlaztty test"));
        assert!(!here.contains("\x1b[2J"));
        assert_eq!(
            here.split("\r\n").position(|row| row.contains(STRIPES)),
            Some(4)
        );
        assert_eq!(
            here.split("\r\n").position(|row| row.contains("Omount")),
            Some(9)
        );
        let kgp = layout(DemoMode::Kgp, false, None);
        assert!(kgp.contains(STRIPES));
        assert!(!kgp.contains("WebView2"));
        let webview = layout(DemoMode::Webview, false, Some(instance));
        assert!(!webview.contains(STRIPES));
        assert_eq!(
            webview.split("\r\n").position(|row| row.contains("Omount")),
            Some(3)
        );
    }
}
