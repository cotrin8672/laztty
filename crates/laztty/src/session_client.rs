use crate::{
    session_pipe,
    session_wire::{
        self as wire, Command, Reply, Request, Snapshot, USER_VAR_QUEUE_CAPACITY, WheelScroll,
    },
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    cell::Cell,
    fs::File,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

pub struct SessionClient(File);

enum QueuedInput {
    Command(Request),
    Scroll(u64, WheelScroll),
    Refresh,
}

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

    pub(crate) fn exchange(&mut self, request: Request) -> Result<Reply> {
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
        let latest = Arc::new(Mutex::new(None::<Result<Snapshot>>));
        let notice = Arc::new(Mutex::new(None));
        let copied = Arc::new(Mutex::new(None));
        let clipboard = copied.clone();
        let slot = latest.clone();
        let message = notice.clone();
        thread::Builder::new()
            .name("session client".into())
            .spawn(move || {
                let mut publish = |mut update: Result<Snapshot>| {
                    let mut slot = slot.lock().unwrap();
                    if let (Some(Ok(previous)), Ok(next)) = (&mut *slot, &mut update)
                        && !previous.user_var_events.is_empty()
                    {
                        // Display frames supersede each other. Keep OSC occurrences in order.
                        let mut events = std::mem::take(&mut previous.user_var_events);
                        let new = std::mem::take(&mut next.user_var_events);
                        events.extend(
                            new.into_iter()
                                .take(USER_VAR_QUEUE_CAPACITY.saturating_sub(events.len())),
                        );
                        next.user_var_events = events;
                    }
                    *slot = Some(update);
                    drop(slot);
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
        commands: mpsc::Receiver<QueuedInput>,
        mut publish: impl FnMut(Result<Snapshot>),
        mut notice: impl FnMut(String),
        mut copied: impl FnMut(String),
    ) -> Result<()> {
        let mut after = None;
        let mut poll = Request::Poll { after };
        loop {
            match self.request(poll)? {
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
                        scroll_ack: None,
                        user_var_events: Vec::new(),
                    }));
                    return Ok(());
                }
                _ => bail!("unexpected session snapshot response"),
            }
            poll = Request::Poll { after };
            let deadline = Instant::now() + Duration::from_millis(16);
            while Instant::now() < deadline {
                match commands.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(QueuedInput::Refresh) => break,
                    Ok(QueuedInput::Scroll(layout, scroll)) => {
                        // Advance the viewport while polling it so a step
                        // needs only one exchange and keeps input order.
                        poll = Request::Scroll {
                            after,
                            layout,
                            scroll,
                        };
                        break;
                    }
                    Ok(QueuedInput::Command(request)) => {
                        let copying = matches!(
                            &request,
                            Request::Command {
                                command: Command::CopyOutput { .. },
                                ..
                            }
                        );
                        let refresh = matches!(&request, Request::PaneCommand { .. });
                        match self.exchange(request)? {
                            Reply::Ok if refresh => break,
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
    commands: mpsc::SyncSender<QueuedInput>,
    latest: Arc<Mutex<Option<Result<Snapshot>>>>,
    notice: Arc<Mutex<Option<String>>>,
    copied: Arc<Mutex<Option<String>>>,
    displayed_layout: Cell<Option<u64>>,
}

impl WindowConnection {
    pub fn refresh(&self) {
        // A full queue still reaches the next scheduled poll.
        let _ = self.commands.try_send(QueuedInput::Refresh);
    }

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
        self.try_send(QueuedInput::Command(Request::Command { layout, command }))
    }

    pub fn send_from_pane(&self, pane_id: u64, command: Command) -> Result<()> {
        self.try_send(QueuedInput::Command(Request::PaneCommand {
            pane_id,
            command,
        }))
    }

    pub fn scroll(&self, scroll: WheelScroll) -> Result<()> {
        let layout = self
            .displayed_layout
            .get()
            .context("the session layout is updating")?;
        self.try_send(QueuedInput::Scroll(layout, scroll))
    }

    fn try_send(&self, input: QueuedInput) -> Result<()> {
        match self.commands.try_send(input) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => bail!("session input queue is full"),
            Err(mpsc::TrySendError::Disconnected(_)) => bail!("session disconnected"),
        }
    }
}
