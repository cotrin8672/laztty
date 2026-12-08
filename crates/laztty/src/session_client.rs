use crate::{
    session_pipe,
    session_wire::{self as wire, Command, Reply, Request, Snapshot},
};
use anyhow::{Result, bail, ensure};
use std::{
    cell::Cell,
    fs::File,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

pub struct SessionClient(File);

impl SessionClient {
    pub fn connect(start: bool) -> Result<Self> {
        let mut client = Self(session_pipe::connect(start)?);
        let expected = session_pipe::build_id()?;
        match client.request(Request::Hello {
            version: wire::VERSION,
            build: expected.clone(),
        })? {
            Reply::Hello {
                version,
                build,
                instance,
                server_pid,
            } if version == wire::VERSION
                && build == expected
                && !instance.is_empty()
                && server_pid != 0 =>
            {
                Ok(client)
            }
            _ => bail!("incompatible session server"),
        }
    }

    pub fn request(&mut self, request: Request) -> Result<Reply> {
        match self.exchange(request)? {
            Reply::Error(message) => bail!("{message}"),
            reply => Ok(reply),
        }
    }

    fn exchange(&mut self, request: Request) -> Result<Reply> {
        wire::write(&mut self.0, &request)?;
        wire::read(&mut self.0)
    }

    pub fn execute(&mut self, request: Request) -> Result<()> {
        ensure!(
            matches!(self.request(request)?, Reply::Ok),
            "unexpected session response"
        );
        Ok(())
    }

    pub fn start(mut self, wake: impl Fn() + Send + 'static) -> Result<WindowConnection> {
        let (commands, receiver) = mpsc::sync_channel(256);
        let latest = Arc::new(Mutex::new(None));
        let notice = Arc::new(Mutex::new(None));
        let copied = Arc::new(Mutex::new(None));
        let clipboard = copied.clone();
        let slot = latest.clone();
        let message = notice.clone();
        thread::Builder::new()
            .name("session client".into())
            .spawn(move || {
                let mut publish = |update| {
                    *slot.lock().unwrap() = Some(update);
                    wake();
                };
                if let Err(error) = self.pump(
                    receiver,
                    &mut publish,
                    |text| {
                        *message.lock().unwrap() = Some(text);
                        wake();
                    },
                    |text| {
                        *clipboard.lock().unwrap() = Some(text);
                        wake();
                    },
                ) {
                    publish(Err(error));
                }
            })?;
        Ok(WindowConnection {
            commands,
            latest,
            notice,
            copied,
            displayed_layout: Cell::new(None),
        })
    }

    fn pump(
        &mut self,
        commands: mpsc::Receiver<(Option<u64>, Command)>,
        mut publish: impl FnMut(Result<Snapshot>),
        mut notice: impl FnMut(String),
        mut copied: impl FnMut(String),
    ) -> Result<()> {
        let mut after = None;
        loop {
            match self.request(Request::Poll { after })? {
                Reply::Snapshot(snapshot) => {
                    after = Some(snapshot.revision);
                    publish(Ok(snapshot));
                }
                Reply::Unchanged => {}
                Reply::Ended => {
                    publish(Ok(Snapshot {
                        revision: 0,
                        layout_revision: 0,
                        grid: (0, 0),
                        active: 0,
                        tab: 0,
                        tabs: 0,
                        labels: Vec::new(),
                        panes: Vec::new(),
                    }));
                    return Ok(());
                }
                _ => bail!("unexpected session snapshot response"),
            }
            let deadline = Instant::now() + Duration::from_millis(16);
            while Instant::now() < deadline {
                match commands.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok((layout, command)) => {
                        let copying = matches!(command, Command::CopyOutput { .. });
                        match self.exchange(Request::Command { layout, command })? {
                            Reply::Ok => {}
                            Reply::CopiedOutput(text) if copying => copied(text),
                            Reply::Error(message) => notice(message),
                            Reply::Ended => break,
                            _ => bail!("unexpected session input response"),
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                }
            }
        }
    }
}

pub struct WindowConnection {
    commands: mpsc::SyncSender<(Option<u64>, Command)>,
    latest: Arc<Mutex<Option<Result<Snapshot>>>>,
    notice: Arc<Mutex<Option<String>>>,
    copied: Arc<Mutex<Option<String>>>,
    displayed_layout: Cell<Option<u64>>,
}

impl WindowConnection {
    pub fn take_copied_output(&self) -> Option<String> {
        self.copied.lock().unwrap().take()
    }

    pub fn take_notice(&self) -> Option<String> {
        self.notice.lock().unwrap().take()
    }

    pub fn take_update(&self) -> Option<Result<Snapshot>> {
        let update = self.latest.lock().unwrap().take();
        if let Some(Ok(snapshot)) = &update {
            self.displayed_layout.set(Some(snapshot.layout_revision));
        }
        update
    }

    pub fn send(&self, command: Command) -> Result<()> {
        let layout = if command.needs_layout() {
            self.displayed_layout.get()
        } else {
            None
        };
        match self.commands.try_send((layout, command)) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => bail!("session input queue is full"),
            Err(mpsc::TrySendError::Disconnected(_)) => bail!("session disconnected"),
        }
    }
}
