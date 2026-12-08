use crate::{
    session_pipe::{self, Scope},
    session_wire::{
        self as wire, ClipboardWrite, Command, Reply, Request, Snapshot, WheelScroll, WindowReply,
    },
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    cell::Cell,
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

const POLL_INTERVAL: Duration = Duration::from_millis(16);

pub struct SessionClient {
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    lifetime: ConnectionLifetime,
}

struct ConnectionLifetime(Arc<Disconnect>);

impl Drop for ConnectionLifetime {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct Disconnect {
    stopped: AtomicBool,
    cancel: Box<dyn Fn() + Send + Sync>,
}

impl Disconnect {
    fn closed(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn close(&self) -> bool {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return false;
        }
        (self.cancel)();
        true
    }
}

impl SessionClient {
    pub fn connect(scope: Scope, start: bool) -> Result<Self> {
        let pipe = session_pipe::connect(scope, start)?;
        let expected = session_pipe::build_id()?;
        let shutdown = pipe.clone();
        Self::from_stream(
            pipe.clone(),
            pipe,
            move || shutdown.cancel(),
            Some(&expected),
        )
    }

    pub fn from_stream(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        cancel: impl Fn() + Send + Sync + 'static,
        expected_build: Option<&str>,
    ) -> Result<Self> {
        let mut client = Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
            lifetime: ConnectionLifetime(Arc::new(Disconnect {
                stopped: AtomicBool::new(false),
                cancel: Box::new(cancel),
            })),
        };
        match client.request(Request::Hello {
            version: wire::VERSION,
            build: expected_build.unwrap_or_default().into(),
        })? {
            Reply::Hello {
                version,
                build,
                instance,
                server_pid,
            } if version == wire::VERSION
                && expected_build.is_none_or(|expected| build == expected)
                && !build.is_empty()
                && !instance.is_empty()
                && server_pid != 0 =>
            {
                Ok(client)
            }
            _ => bail!("incompatible session server"),
        }
    }

    pub fn request(&mut self, request: Request) -> Result<Reply> {
        wire::write(&mut self.writer, &request)?;
        match wire::read(&mut self.reader)? {
            Reply::Error(message) => bail!("{message}"),
            reply => Ok(reply),
        }
    }

    pub fn execute(&mut self, request: Request) -> Result<()> {
        ensure!(
            matches!(self.request(request)?, Reply::Ok),
            "unexpected session response"
        );
        Ok(())
    }

    pub fn start(self, wake: impl Fn() + Send + Sync + 'static) -> Result<WindowConnection> {
        let Self {
            reader,
            writer,
            lifetime,
        } = self;
        let (commands, pending) = mpsc::sync_channel(256);
        let window = Arc::new(WindowWorker {
            state: Mutex::default(),
            disconnect: lifetime.0.clone(),
            wake: Box::new(wake),
        });
        let receiving = window.clone();
        thread::Builder::new()
            .name("session window receive".into())
            .spawn(move || receiving.finish(receiving.read(reader)))?;
        let sending = window.clone();
        thread::Builder::new()
            .name("session window send".into())
            .spawn(move || sending.finish(sending.write(writer, pending)))?;
        Ok(WindowConnection {
            commands,
            window,
            displayed_layout: Cell::new(None),
            focus: Cell::new((false, 0)),
            _lifetime: lifetime,
        })
    }
}

pub(crate) enum WindowUpdate {
    Snapshot(Snapshot),
    Ended,
}

#[derive(Default)]
struct WindowState {
    after: Option<u64>,
    polling: bool,
    latest: Option<Result<WindowUpdate>>,
    notice: Option<String>,
    copied: Option<String>,
    clipboard: Option<ClipboardWrite>,
}

struct WindowWorker {
    state: Mutex<WindowState>,
    disconnect: Arc<Disconnect>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl WindowWorker {
    fn read(&self, mut reader: impl Read) -> Result<()> {
        match wire::read(&mut reader)? {
            Reply::Ok => (),
            Reply::Error(message) => bail!("{message}"),
            _ => bail!("unexpected session window handshake response"),
        }
        loop {
            let WindowReply {
                view,
                clipboard,
                copied,
                notice,
            } = wire::read(&mut reader)?;
            let update = match view {
                Reply::Snapshot(snapshot) => Some(WindowUpdate::Snapshot(snapshot)),
                Reply::Unchanged => None,
                Reply::Ended => Some(WindowUpdate::Ended),
                Reply::Error(message) => bail!("{message}"),
                _ => bail!("unexpected session window view"),
            };
            let ended = matches!(update, Some(WindowUpdate::Ended));
            let notify =
                update.is_some() || clipboard.is_some() || copied.is_some() || notice.is_some();
            {
                let mut state = self.state.lock().unwrap();
                ensure!(state.polling, "unexpected session window poll response");
                state.polling = false;
                if let Some(update) = update {
                    if let WindowUpdate::Snapshot(snapshot) = &update {
                        state.after = Some(snapshot.revision);
                    }
                    state.latest = Some(Ok(update));
                }
                if let Some(clipboard) = clipboard {
                    state.clipboard = Some(clipboard);
                }
                if let Some(copied) = copied {
                    state.copied = Some(copied);
                }
                if let Some(notice) = notice {
                    state.notice = Some(notice);
                }
            }
            if notify {
                (self.wake)();
            }
            if ended {
                return Ok(());
            }
        }
    }

    fn write(&self, mut writer: impl Write, commands: mpsc::Receiver<Request>) -> Result<()> {
        wire::write(&mut writer, &Request::StartWindow)?;
        let mut deadline = Instant::now();
        while !self.disconnect.closed() {
            let now = Instant::now();
            if now >= deadline {
                let poll = {
                    let mut state = self.state.lock().unwrap();
                    if state.polling {
                        None
                    } else {
                        state.polling = true;
                        Some(Request::Poll { after: state.after })
                    }
                };
                if let Some(poll) = poll {
                    wire::write(&mut writer, &poll)?;
                }
                deadline = now + POLL_INTERVAL;
            }
            match commands.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(request) => {
                    if matches!(request, Request::Scroll { .. }) {
                        deadline = Instant::now();
                    }
                    wire::write(&mut writer, &request)?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
        Ok(())
    }

    fn finish(&self, result: Result<()>) {
        if self.disconnect.close()
            && let Err(error) = result
        {
            self.state.lock().unwrap().latest = Some(Err(error));
            (self.wake)();
        }
    }
}

pub struct WindowConnection {
    commands: mpsc::SyncSender<Request>,
    window: Arc<WindowWorker>,
    displayed_layout: Cell<Option<u64>>,
    focus: Cell<(bool, u64)>,
    _lifetime: ConnectionLifetime,
}

impl WindowConnection {
    pub fn take_copied_output(&self) -> Option<String> {
        self.window.state.lock().unwrap().copied.take()
    }

    pub fn take_clipboard(&self) -> Option<String> {
        let clipboard = self.window.state.lock().unwrap().clipboard.take()?;
        let (focused, epoch) = self.focus.get();
        (focused && epoch == clipboard.epoch).then_some(clipboard.text)
    }

    pub fn take_notice(&self) -> Option<String> {
        self.window.state.lock().unwrap().notice.take()
    }

    pub fn take_update(&self) -> Option<Result<WindowUpdate>> {
        let update = self.window.state.lock().unwrap().latest.take();
        if let Some(Ok(WindowUpdate::Snapshot(snapshot))) = &update {
            self.displayed_layout.set(Some(snapshot.layout_revision));
        }
        update
    }

    pub fn focus(&self, focused: bool) -> Result<()> {
        let (was_focused, epoch) = self.focus.get();
        if was_focused == focused {
            return Ok(());
        }
        let epoch = epoch.wrapping_add(1);
        self.focus.set((focused, epoch));
        self.try_send(Request::WindowFocus { focused, epoch })
    }

    pub fn send(&self, command: Command) -> Result<()> {
        let layout = if command.needs_layout() {
            self.displayed_layout.get()
        } else {
            None
        };
        self.try_send(Request::Command { layout, command })
    }

    pub fn scroll(&self, scroll: WheelScroll) -> Result<()> {
        let layout = self
            .displayed_layout
            .get()
            .context("the session layout is updating")?;
        self.try_send(Request::Scroll {
            after: None,
            layout,
            scroll,
        })
    }

    fn try_send(&self, request: Request) -> Result<()> {
        ensure!(!self.window.disconnect.closed(), "session disconnected");
        match self.commands.try_send(request) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => bail!("session input queue is full"),
            Err(mpsc::TrySendError::Disconnected(_)) => bail!("session disconnected"),
        }
    }
}
