use crate::{
    session_pipe::{self, Scope},
    session_wire::{
        self as wire, ClipboardParts, ClipboardReadPrompt, ClipboardWrite, Command, Reply, Request,
        Snapshot, USER_VAR_QUEUE_CAPACITY, WheelScroll, WindowReply, clipboard_part,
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
const INPUT_QUEUE_CAPACITY: usize = 256;

pub struct SessionClient {
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    lifetime: ConnectionLifetime,
    window_started: bool,
    local_pipe: bool,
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
        let mut client = Self::from_stream(
            pipe.clone(),
            pipe,
            move || shutdown.cancel(),
            Some(&expected),
        )?;
        client.local_pipe = true;
        Ok(client)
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
            window_started: false,
            local_pipe: false,
        };
        match client.request(Request::Hello {
            version: wire::VERSION,
            build: expected_build.unwrap_or_default().into(),
            large_views: true,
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
        match self.exchange(request)? {
            Reply::Error(message) => bail!("{message}"),
            reply => Ok(reply),
        }
    }

    pub(crate) fn exchange(&mut self, request: Request) -> Result<Reply> {
        wire::write(&mut self.writer, &request)?;
        match request {
            Request::Poll { .. } | Request::Scroll { .. } => wire::read_view(&mut self.reader),
            _ => wire::read(&mut self.reader),
        }
    }

    pub fn execute(&mut self, request: Request) -> Result<()> {
        ensure!(
            matches!(self.request(request)?, Reply::Ok),
            "unexpected session response"
        );
        Ok(())
    }

    pub fn prepare_window(&mut self) -> Result<()> {
        self.execute(Request::StartWindow)?;
        self.window_started = true;
        Ok(())
    }

    pub fn watch_view(&mut self, hwnd: u64) -> Result<Option<String>> {
        if !self.local_pipe {
            return Ok(None);
        }
        ensure!(
            !self.window_started,
            "the session window connection is already streaming"
        );
        match self.exchange(Request::WatchView { hwnd })? {
            Reply::Ok => Ok(None),
            Reply::Error(message) => Ok(Some(message)),
            _ => bail!("unexpected session update watch response"),
        }
    }

    pub fn start(self, wake: impl Fn() + Send + Sync + 'static) -> Result<WindowConnection> {
        let Self {
            reader,
            writer,
            lifetime,
            window_started,
            ..
        } = self;
        let (commands, pending) = mpsc::sync_channel(INPUT_QUEUE_CAPACITY);
        let window = Arc::new(WindowWorker {
            state: Mutex::default(),
            disconnect: lifetime.0.clone(),
            wake: Box::new(wake),
        });
        let receiving = window.clone();
        let refresh = commands.clone();
        thread::Builder::new()
            .name("session window receive".into())
            .spawn(move || receiving.finish(receiving.read(reader, window_started, refresh)))?;
        let sending = window.clone();
        thread::Builder::new()
            .name("session window send".into())
            .spawn(move || sending.finish(sending.write(writer, pending, window_started)))?;
        Ok(WindowConnection {
            commands,
            window,
            displayed_layout: Cell::new(None),
            selections: Cell::new(0),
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
    refresh_after_poll: bool,
    focus: (bool, u64),
    /// Selection commands written before the poll in flight.
    polled_selections: u64,
    /// Selection commands reflected by `latest`.
    latest_selections: u64,
    /// Selection commands reflected by the snapshot the window last took.
    taken_selections: u64,
    latest: Option<Result<WindowUpdate>>,
    notice: Option<String>,
    copied: Option<String>,
    clipboard: Option<ClipboardWrite>,
    /// Parts of a large write. The system clipboard keeps its contents until
    /// a whole write is ready.
    clipboard_parts: ClipboardParts,
    clipboard_read: Option<ClipboardReadPrompt>,
    clipboard_reply: Option<(u64, Option<String>)>,
}

struct WindowWorker {
    state: Mutex<WindowState>,
    disconnect: Arc<Disconnect>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl WindowWorker {
    fn read(
        &self,
        mut reader: impl Read,
        window_started: bool,
        commands: mpsc::SyncSender<Request>,
    ) -> Result<()> {
        if !window_started {
            match wire::read(&mut reader)? {
                Reply::Ok => (),
                Reply::Error(message) => bail!("{message}"),
                _ => bail!("unexpected session window handshake response"),
            }
        }
        loop {
            let WindowReply {
                view,
                clipboard,
                clipboard_read,
                copied,
                notice,
            } = wire::read_view(&mut reader)?;
            let update = match view {
                Reply::Snapshot(snapshot) => Some(WindowUpdate::Snapshot(snapshot)),
                Reply::Unchanged => None,
                Reply::Ended => Some(WindowUpdate::Ended),
                Reply::Error(message) => bail!("{message}"),
                _ => bail!("unexpected session window view"),
            };
            let ended = matches!(update, Some(WindowUpdate::Ended));
            let notify = update.is_some()
                || clipboard.is_some()
                || copied.is_some()
                || notice.is_some()
                || clipboard_read.is_some();
            let refresh = {
                let mut state = self.state.lock().unwrap();
                ensure!(state.polling, "unexpected session window poll response");
                state.polling = false;
                // The server captures a view after applying every request
                // written before its poll. Unchanged confirms the newest view
                // the window has, whether it is still pending or already taken.
                let synced = state.polled_selections;
                if update.is_some() || state.latest.is_some() {
                    state.latest_selections = synced;
                } else {
                    state.taken_selections = synced;
                }
                if let Some(mut update) = update {
                    if let WindowUpdate::Snapshot(snapshot) = &mut update {
                        state.after = Some(snapshot.revision);
                        if let Some(Ok(WindowUpdate::Snapshot(previous))) = &mut state.latest {
                            // Frames supersede each other. Keep pending OSC occurrences in order.
                            let mut events = std::mem::take(&mut previous.user_var_events);
                            events.extend(
                                std::mem::take(&mut snapshot.user_var_events)
                                    .into_iter()
                                    .take(USER_VAR_QUEUE_CAPACITY.saturating_sub(events.len())),
                            );
                            snapshot.user_var_events = events;
                        } else {
                            snapshot.user_var_events.truncate(USER_VAR_QUEUE_CAPACITY);
                        }
                    }
                    state.latest = Some(Ok(update));
                }
                if let Some(ClipboardWrite { epoch, text, part }) = clipboard
                    && let Some(text) = state.clipboard_parts.accept(part, text)
                {
                    state.clipboard = Some(ClipboardWrite {
                        epoch,
                        text,
                        part: None,
                    });
                }
                if let Some(read) = clipboard_read {
                    state.clipboard_read = Some(read);
                }
                if let Some(copied) = copied {
                    state.copied = Some(copied);
                }
                if let Some(notice) = notice {
                    state.notice = Some(notice);
                }
                std::mem::take(&mut state.refresh_after_poll)
            };
            if notify {
                (self.wake)();
            }
            if ended {
                return Ok(());
            }
            if refresh {
                // The notification arrived while the previous poll was in flight.
                let _ = commands.try_send(Request::Poll { after: None });
            }
        }
    }

    fn write(
        &self,
        mut writer: impl Write,
        commands: mpsc::Receiver<Request>,
        window_started: bool,
    ) -> Result<()> {
        if !window_started {
            wire::write(&mut writer, &Request::StartWindow)?;
        }
        let mut deadline = Instant::now();
        let mut sent_focus_epoch = 0;
        let mut written_selections = 0u64;
        while !self.disconnect.closed() {
            self.write_clipboard_reply(&mut writer)?;
            let now = Instant::now();
            if now >= deadline {
                self.write_focus(&mut writer, &mut sent_focus_epoch)?;
                let poll = {
                    let mut state = self.state.lock().unwrap();
                    if state.polling {
                        None
                    } else {
                        state.polling = true;
                        state.polled_selections = written_selections;
                        Some(Request::Poll { after: state.after })
                    }
                };
                if let Some(poll) = poll {
                    wire::write(&mut writer, &poll)?;
                }
                deadline = now + POLL_INTERVAL;
            }
            match commands.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Request::Poll { .. }) => {
                    // A queued refresh takes the latest revision when it is sent.
                    let mut state = self.state.lock().unwrap();
                    if state.polling {
                        state.refresh_after_poll = true;
                    } else {
                        deadline = Instant::now();
                    }
                }
                Ok(request) => {
                    self.write_focus(&mut writer, &mut sent_focus_epoch)?;
                    if matches!(
                        request,
                        Request::Scroll { .. } | Request::PaneCommand { .. }
                    ) {
                        deadline = Instant::now();
                    }
                    if changes_selection(&request) {
                        written_selections = written_selections.wrapping_add(1);
                    }
                    wire::write(&mut writer, &request)?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
        Ok(())
    }

    fn write_focus(&self, writer: &mut impl Write, sent_epoch: &mut u64) -> Result<()> {
        let (focused, epoch) = self.state.lock().unwrap().focus;
        if epoch != *sent_epoch {
            wire::write(
                writer,
                &Request::WindowFocus {
                    focused,
                    epoch,
                    clipboard_transfer: true,
                },
            )?;
            *sent_epoch = epoch;
        }
        Ok(())
    }

    /// Send the decision about an offered read. Text larger than one message
    /// goes in consecutive parts on this writer, ahead of later requests.
    fn write_clipboard_reply(&self, writer: &mut impl Write) -> Result<()> {
        let Some((id, text)) = self.state.lock().unwrap().clipboard_reply.take() else {
            return Ok(());
        };
        let Some(text) = text else {
            return wire::write(
                writer,
                &Request::ClipboardReply {
                    id,
                    text: None,
                    part: None,
                },
            );
        };
        let mut offset = 0;
        loop {
            let (part, slice) = clipboard_part(id, &text, offset);
            wire::write(
                writer,
                &Request::ClipboardReply {
                    id,
                    text: Some(slice.to_owned()),
                    part,
                },
            )?;
            offset += slice.len();
            if offset >= text.len() {
                return Ok(());
            }
        }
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
    /// Selection commands queued by this window, in request order.
    selections: Cell<u64>,
    _lifetime: ConnectionLifetime,
}

fn changes_selection(request: &Request) -> bool {
    matches!(
        request,
        Request::Command { command, .. } | Request::PaneCommand { command, .. }
            if command.changes_selection()
    )
}

impl WindowConnection {
    pub fn refresh(&self) {
        // A full queue still reaches the next scheduled poll.
        let _ = self.commands.try_send(Request::Poll { after: None });
    }

    pub fn take_copied_output(&self) -> Option<String> {
        self.window.state.lock().unwrap().copied.take()
    }

    pub fn take_clipboard(&self) -> Option<String> {
        let mut state = self.window.state.lock().unwrap();
        let clipboard = state.clipboard.take()?;
        let (focused, epoch) = state.focus;
        (focused && epoch == clipboard.epoch).then_some(clipboard.text)
    }

    /// The latest OSC 52 query offered to this window. A newer offer replaces
    /// an undecided one; the server has already released the older query.
    pub fn take_clipboard_read(&self) -> Option<ClipboardReadPrompt> {
        self.window.state.lock().unwrap().clipboard_read.take()
    }

    /// Answer an offered query with clipboard text, or deny it with `None`.
    pub fn answer_clipboard_read(&self, id: u64, text: Option<String>) {
        // The writer sends this within one poll interval.
        self.window.state.lock().unwrap().clipboard_reply = Some((id, text));
    }

    pub fn take_notice(&self) -> Option<String> {
        self.window.state.lock().unwrap().notice.take()
    }

    pub fn take_update(&self) -> Option<Result<WindowUpdate>> {
        let mut state = self.window.state.lock().unwrap();
        let update = state.latest.take();
        if let Some(Ok(WindowUpdate::Snapshot(snapshot))) = &update {
            self.displayed_layout.set(Some(snapshot.layout_revision));
            state.taken_selections = state.latest_selections;
        }
        update
    }

    /// Whether a tab or pane change queued by this window may be missing from
    /// the last snapshot it took. Unaddressed input should then follow the
    /// server's selection for this view, which applies requests in order.
    pub fn selection_pending(&self) -> bool {
        self.window.state.lock().unwrap().taken_selections != self.selections.get()
    }

    pub fn focus(&self, focused: bool) -> Result<()> {
        // The current focus guards received clipboard writes immediately. The
        // writer sends this same state when it reaches the next poll or input.
        let mut state = self.window.state.lock().unwrap();
        let (was_focused, epoch) = state.focus;
        if was_focused != focused {
            state.focus = (focused, epoch.wrapping_add(1));
        }
        ensure!(!self.window.disconnect.closed(), "session disconnected");
        Ok(())
    }

    pub fn send(&self, command: Command) -> Result<()> {
        let layout = if command.needs_layout() {
            self.displayed_layout.get()
        } else {
            None
        };
        self.try_send(Request::Command { layout, command })
    }

    pub fn send_from_pane(&self, pane_id: u64, command: Command) -> Result<()> {
        self.try_send(Request::PaneCommand { pane_id, command })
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
        let selects = changes_selection(&request);
        match self.commands.try_send(request) {
            Ok(()) => {
                if selects {
                    self.selections.set(self.selections.get().wrapping_add(1));
                }
                Ok(())
            }
            Err(mpsc::TrySendError::Full(_)) => bail!("session input queue is full"),
            Err(mpsc::TrySendError::Disconnected(_)) => bail!("session disconnected"),
        }
    }
}
