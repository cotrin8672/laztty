use crate::lock_or_recover;
use crate::{
    dnd::DndHub,
    session_frame::{ReceivedCells, WireImagePixelCache},
    session_pipe::{self, Scope},
    session_wire::{
        self as wire, ClipboardParts, ClipboardReadPrompt, ClipboardWrite, Command, Reply, Request,
        SHELL_EVENT_QUEUE_CAPACITY, Snapshot, WheelScroll, WindowReply, WireCodec, clipboard_part,
    },
};
use anyhow::{Context, Result, bail, ensure};
use laztty_terminal_api::DndInput;
use std::{
    cell::Cell,
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

mod local;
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
    features: Vec<String>,
    codec: WireCodec,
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
        Self::handshake(
            pipe.clone(),
            pipe,
            move || shutdown.cancel(),
            Some(&expected),
            Some(scope),
        )
    }

    pub fn from_stream(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        cancel: impl Fn() + Send + Sync + 'static,
        expected_build: Option<&str>,
    ) -> Result<Self> {
        Self::handshake(reader, writer, cancel, expected_build, None)
    }

    fn handshake(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        cancel: impl Fn() + Send + Sync + 'static,
        expected_build: Option<&str>,
        scope: Option<Scope>,
    ) -> Result<Self> {
        let mut client = Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
            lifetime: ConnectionLifetime(Arc::new(Disconnect {
                stopped: AtomicBool::new(false),
                cancel: Box::new(cancel),
            })),
            window_started: false,
            local_pipe: scope.is_some(),
            features: Vec::new(),
            codec: WireCodec::Json,
        };
        match client.request(Request::Hello {
            version: wire::VERSION,
            build: expected_build.unwrap_or_default().into(),
            large_views: true,
            binary_wire: true,
            workspace_recovery: scope == Some(Scope::Logon),
            program_resume: scope == Some(Scope::Logon),
        })? {
            Reply::Hello {
                version,
                build,
                instance,
                server_pid,
                mut features,
            } if version == wire::VERSION
                && expected_build.is_none_or(|expected| build == expected)
                && !build.is_empty()
                && !instance.is_empty()
                && server_pid != 0 =>
            {
                if scope == Some(Scope::Logon) {
                    session_pipe::generations::check_instance(&instance)?;
                }
                if features
                    .iter()
                    .any(|feature| feature == wire::FEATURE_BINARY_WIRE)
                {
                    client.codec = WireCodec::Binary;
                }
                if scope != Some(Scope::Logon) {
                    features.retain(|feature| {
                        !matches!(
                            feature.as_str(),
                            wire::FEATURE_WORKSPACE_RECOVERY
                                | wire::FEATURE_PROGRAM_RESUME
                                | wire::FEATURE_STORAGE_UNAVAILABLE
                        )
                    });
                }
                client.features = features;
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

    pub(crate) fn exchange(&mut self, mut request: Request) -> Result<Reply> {
        // Only an explicit storage failure permits a downgrade. A missing
        // feature on an older peer must not silently change recovery policy.
        if let Request::Create { launch, .. } | Request::CreateAuto { launch } = &mut request
            && launch.program_resume
            && self
                .features
                .iter()
                .any(|f| f == wire::FEATURE_STORAGE_UNAVAILABLE)
        {
            tracing::warn!("workspace storage unavailable; starting without program resume");
            launch.program_resume = false;
            launch.resume_rules.clear();
        }
        ensure!(
            !matches!(
                request,
                Request::Command { ref command, .. } if command.is_program_resume()
            ),
            "program resume decisions require a session window"
        );
        check_program_resume(&request, self.supports_program_resume())?;
        if matches!(
            request,
            Request::ListRecoverable | Request::Recover { .. } | Request::Discard { .. }
        ) {
            ensure!(
                !self
                    .features
                    .iter()
                    .any(|f| f == wire::FEATURE_STORAGE_UNAVAILABLE),
                "workspace storage unavailable; check the local workspace directory and restart the server"
            );
            ensure!(
                self.features
                    .iter()
                    .any(|feature| feature == wire::FEATURE_WORKSPACE_RECOVERY),
                "workspace recovery requires a compatible local session server"
            );
        }
        wire::write_with(&mut self.writer, &request, self.codec)?;
        match request {
            Request::Poll { .. } | Request::Scroll { .. } => {
                wire::read_view_with(&mut self.reader, self.codec)
            }
            _ => wire::read_with(&mut self.reader, self.codec),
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

    /// The server exchanges kitty drag and drop requests with this owner.
    pub fn supports_kitty_dnd(&self) -> bool {
        self.features
            .iter()
            .any(|feature| feature == wire::FEATURE_KITTY_DND)
    }

    pub fn supports_adjust_pane(&self) -> bool {
        self.features
            .iter()
            .any(|feature| feature == wire::FEATURE_ADJUST_PANE)
    }

    fn supports_program_resume(&self) -> bool {
        self.features
            .iter()
            .any(|feature| feature == wire::FEATURE_PROGRAM_RESUME)
    }

    /// Start streaming. Drag and drop events go to `dnd` from the receive
    /// thread, so transfers keep running during a modal native drag.
    pub fn start(
        mut self,
        wake: impl Fn() + Send + Sync + 'static,
        dnd: Option<Arc<DndHub>>,
    ) -> Result<WindowConnection> {
        let remote = !self.local_pipe;
        let local = self.attached_session()?;
        let dnd = dnd.filter(|_| self.supports_kitty_dnd());
        let adjust_pane = self.supports_adjust_pane();
        let orzma_apc = !remote
            && self.local_pipe
            && self.features.iter().any(|f| f == wire::FEATURE_ORZMA_APC);
        let history = self.features.iter().any(|f| f == wire::FEATURE_HISTORY);
        let local_paste = self.features.iter().any(|f| f == wire::FEATURE_LOCAL_PASTE);
        let program_resume = self.supports_program_resume();
        let cell_deltas = self.codec == WireCodec::Binary
            && self
                .features
                .iter()
                .any(|feature| feature == wire::FEATURE_CELL_DELTAS);
        let Self {
            reader,
            writer,
            lifetime,
            window_started,
            codec,
            ..
        } = self;
        let (commands, pending) = mpsc::sync_channel(INPUT_QUEUE_CAPACITY);
        let (dnd_data, pending_dnd) = mpsc::sync_channel(8);
        let window = Arc::new(WindowWorker {
            program_resume,
            cell_deltas,
            state: Mutex::default(),
            disconnect: lifetime.0.clone(),
            wake: Box::new(wake),
            dnd,
        });
        let receiving = window.clone();
        let refresh = commands.clone();
        thread::Builder::new()
            .name("session window receive".into())
            .spawn(move || {
                receiving.finish(receiving.read(reader, codec, window_started, refresh))
            })?;
        let sending = window.clone();
        thread::Builder::new()
            .name("session window send".into())
            .spawn(move || {
                sending.finish(sending.write(writer, codec, pending, pending_dnd, window_started))
            })?;
        Ok(WindowConnection {
            remote,
            local,
            commands,
            window,
            displayed_layout: Cell::new(None),
            selections: Cell::new(0),
            adjust_pane,
            orzma_apc,
            history,
            local_paste,
            _lifetime: lifetime,
            dnd_data,
        })
    }
}

pub(crate) enum WindowUpdate {
    Snapshot(Snapshot),
    Ended,
}

#[derive(Default)]
struct WindowState {
    pushes: std::collections::VecDeque<wire::WindowPush>,
    push_bytes: usize,
    missed_events: bool,
    after: Option<u64>,
    resync_cells: bool,
    polling: bool,
    refresh_after_poll: bool,
    focus: (bool, u64),
    enable_webviews: bool,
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
    program_prompt: Option<wire::ProgramPrompt>,
    link: Option<wire::LinkResult>,
    clipboard_reply: Option<(u64, Option<String>)>,
}

impl WindowState {
    fn queue_webview(&mut self, mut push: wire::WindowPush) -> Result<bool> {
        let mut cost = push.cost();
        // A stalled GUI can receive another full body before it consumes the
        // first one. Fail that resource only and preserve space for replies.
        if self.push_bytes + cost > 96 << 20
            && let wire::PagePush::Asset {
                request,
                status: 200,
                ..
            } = push.action
        {
            push.action = wire::PagePush::Asset {
                request,
                status: 503,
                mime: String::new(),
                bytes: Vec::new(),
            };
            cost = push.cost();
        }
        // A modal dialog can suspend GUI dispatch indefinitely. Reserve room
        // for replies, assets and lifecycle operations. After a gap, withhold
        // deltas until the GUI has drained older updates and can resynchronize.
        if matches!(push.action, wire::PagePush::Resync)
            || matches!(push.action, wire::PagePush::Event { .. })
                && (self.missed_events
                    || self.pushes.len() >= 256
                    || self.push_bytes + cost > 32 << 20)
        {
            let notify = !self.missed_events;
            self.missed_events = true;
            return Ok(notify);
        }
        ensure!(
            self.pushes.len() < 512 && cost <= (128 << 20) - self.push_bytes,
            "session page delivery queue overflow"
        );
        self.push_bytes += cost;
        self.pushes.push_back(push);
        Ok(true)
    }

    fn needs_page_drain(&self) -> bool {
        // Navigation history and RPC responses must stay ordered. Leave the
        // modal loop with headroom for messages in flight until the next tick.
        self.pushes.len() >= 384 || self.push_bytes >= 96 << 20
    }

    fn take_event_gap(&mut self) -> bool {
        self.pushes.is_empty() && std::mem::take(&mut self.missed_events)
    }

    fn record_view_reply(&mut self, received: ReceivedView) {
        if let Some(revision) = received.resync {
            // The image cache received this revision, but we cannot use
            // its cells as the next base or confirm a displayed selection.
            // Until a usable snapshot arrives, input must still follow the
            // server's selection rather than naming a possibly stale pane.
            self.after = Some(revision);
            self.resync_cells = true;
            self.refresh_after_poll = true;
        } else {
            self.record_update(received.update);
        }
    }

    fn record_update(&mut self, update: Option<WindowUpdate>) {
        // The server captures a view after applying every request
        // written before its poll. Unchanged confirms the newest view
        // the window has, whether it is still pending or already taken.
        let synced = self.polled_selections;
        if update.is_some() || self.latest.is_some() {
            self.latest_selections = synced;
        } else {
            self.taken_selections = synced;
        }
        if let Some(mut update) = update {
            if let WindowUpdate::Snapshot(snapshot) = &mut update {
                self.after = Some(snapshot.revision);
                if let Some(Ok(WindowUpdate::Snapshot(previous))) = &mut self.latest {
                    // Frames supersede each other. Keep pending OSC occurrences in order.
                    let mut events = std::mem::take(&mut previous.shell_events);
                    append_shell_events(&mut events, snapshot);
                    snapshot.shell_events = events;
                } else {
                    snapshot.shell_events.truncate(SHELL_EVENT_QUEUE_CAPACITY);
                }
            }
            self.latest = Some(Ok(update));
        }
    }
}

fn append_shell_events(events: &mut Vec<wire::PaneEvent>, snapshot: &mut Snapshot) {
    let remaining = SHELL_EVENT_QUEUE_CAPACITY.saturating_sub(events.len());
    events.extend(
        std::mem::take(&mut snapshot.shell_events)
            .into_iter()
            .take(remaining),
    );
}

#[derive(Default)]
struct ReceivedView {
    update: Option<WindowUpdate>,
    resync: Option<u64>,
}

struct WindowReceiver {
    images: Option<WireImagePixelCache>,
    cells: Option<ReceivedCells>,
    deferred_shell_events: Vec<wire::PaneEvent>,
}

impl WindowReceiver {
    fn new(codec: WireCodec, cell_deltas: bool) -> Self {
        Self {
            images: (codec == WireCodec::Binary).then(WireImagePixelCache::default),
            cells: cell_deltas.then(ReceivedCells::default),
            deferred_shell_events: Vec::new(),
        }
    }

    fn resolve(&mut self, view: Reply) -> Result<ReceivedView> {
        match view {
            Reply::Snapshot(snapshot) => self.resolve_snapshot(snapshot),
            Reply::Unchanged => {
                ensure!(
                    !self
                        .cells
                        .as_ref()
                        .is_some_and(ReceivedCells::awaiting_full),
                    "expected full cells after session resync"
                );
                Ok(ReceivedView::default())
            }
            Reply::Ended => Ok(ReceivedView {
                update: Some(WindowUpdate::Ended),
                resync: None,
            }),
            Reply::Error(message) => bail!("{message}"),
            _ => bail!("unexpected session window view"),
        }
    }

    fn resolve_snapshot(&mut self, mut snapshot: Snapshot) -> Result<ReceivedView> {
        if let Some(cache) = &mut self.images {
            for pane in &mut snapshot.panes {
                pane.frame.touch_cached_images(cache)?;
            }
            for pane in &mut snapshot.panes {
                pane.frame.commit_uncached_images(cache)?;
            }
        }
        if let Some(cells) = &mut self.cells
            && !cells.apply(&mut snapshot)?
        {
            // The server already drained these occurrences. Keep their
            // order across a full-cell resynchronization.
            append_shell_events(&mut self.deferred_shell_events, &mut snapshot);
            return Ok(ReceivedView {
                update: None,
                resync: Some(snapshot.revision),
            });
        }
        if !self.deferred_shell_events.is_empty() {
            append_shell_events(&mut self.deferred_shell_events, &mut snapshot);
            snapshot.shell_events = std::mem::take(&mut self.deferred_shell_events);
        }
        Ok(ReceivedView {
            update: Some(WindowUpdate::Snapshot(snapshot)),
            resync: None,
        })
    }
}

struct WindowWorker {
    program_resume: bool,
    cell_deltas: bool,
    state: Mutex<WindowState>,
    disconnect: Arc<Disconnect>,
    wake: Box<dyn Fn() + Send + Sync>,
    dnd: Option<Arc<DndHub>>,
}

impl WindowWorker {
    fn receive_webview(&self, push: wire::WindowPush) -> Result<()> {
        let notify = lock_or_recover(&self.state).queue_webview(push)?;
        if notify {
            (self.wake)();
        }
        Ok(())
    }

    fn read(
        &self,
        mut reader: impl Read,
        codec: WireCodec,
        window_started: bool,
        commands: mpsc::SyncSender<Request>,
    ) -> Result<()> {
        if !window_started {
            match wire::read_with(&mut reader, codec)? {
                Reply::Ok => (),
                Reply::Error(message) => bail!("{message}"),
                _ => bail!("unexpected session window handshake response"),
            }
        }
        let mut receiver = WindowReceiver::new(codec, self.cell_deltas);
        let mut stream = wire::WindowReader::default();
        loop {
            let WindowReply {
                link,
                dnd,
                view,
                clipboard,
                clipboard_read,
                program_prompt,
                copied,
                notice,
            } = stream.read(&mut reader, codec, |push| self.receive_webview(push))?;
            ensure!(
                program_prompt.is_none() || self.program_resume,
                "unexpected program prompt"
            );
            let received = receiver.resolve(view)?;
            if let Some(hub) = &self.dnd {
                // The hub wakes the window itself when it has UI work.
                for wire::PaneDnd { pane, event } in dnd {
                    hub.deliver(pane, event);
                }
            }
            let ended = matches!(received.update, Some(WindowUpdate::Ended));
            let notify = received.update.is_some()
                || clipboard.is_some()
                || copied.is_some()
                || notice.is_some()
                || program_prompt.is_some()
                || link.is_some()
                || clipboard_read.is_some();
            let refresh = {
                let mut state = lock_or_recover(&self.state);
                ensure!(state.polling, "unexpected session window poll response");
                state.polling = false;
                state.record_view_reply(received);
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
                if program_prompt.is_some() {
                    state.program_prompt = program_prompt;
                }
                if link.is_some() {
                    state.link = link;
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
        codec: WireCodec,
        commands: mpsc::Receiver<Request>,
        dnd_data: mpsc::Receiver<Request>,
        window_started: bool,
    ) -> Result<()> {
        if !window_started {
            wire::write_with(&mut writer, &Request::StartWindow, codec)?;
        }
        let mut deadline = Instant::now();
        let mut sent_focus_epoch = 0;
        let mut written_selections = 0u64;
        while !self.disconnect.closed() {
            self.write_clipboard_reply(&mut writer, codec)?;
            let now = Instant::now();
            if now >= deadline {
                self.write_window_state(&mut writer, codec, &mut sent_focus_epoch)?;
                if let Some(poll) = self.begin_poll(written_selections) {
                    wire::write_with(&mut writer, &poll, codec)?;
                }
                deadline = now + POLL_INTERVAL;
            }
            // Give foreground input a chance between bounded file chunks.
            let next = match commands.try_recv() {
                Ok(request) => Ok(request),
                Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                Err(mpsc::TryRecvError::Empty) => dnd_data.try_recv().or_else(|_| {
                    commands.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                }),
            };
            match next {
                Ok(Request::Poll { .. }) => {
                    // A queued refresh takes the latest revision when it is sent.
                    let mut state = lock_or_recover(&self.state);
                    if state.polling {
                        state.refresh_after_poll = true;
                    } else {
                        deadline = Instant::now();
                    }
                }
                Ok(request) => {
                    self.write_window_state(&mut writer, codec, &mut sent_focus_epoch)?;
                    if matches!(
                        request,
                        Request::Scroll { .. } | Request::PaneCommand { .. }
                    ) {
                        deadline = Instant::now();
                    }
                    if changes_selection(&request) {
                        written_selections = written_selections.wrapping_add(1);
                    }
                    wire::write_with(&mut writer, &request, codec)?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
        Ok(())
    }

    fn begin_poll(&self, written_selections: u64) -> Option<Request> {
        let mut state = lock_or_recover(&self.state);
        if state.polling {
            return None;
        }
        state.polling = true;
        state.polled_selections = written_selections;
        Some(if self.cell_deltas {
            Request::PollCells {
                after: state.after,
                resync: std::mem::take(&mut state.resync_cells),
            }
        } else {
            Request::Poll { after: state.after }
        })
    }

    fn write_window_state(
        &self,
        writer: &mut impl Write,
        codec: WireCodec,
        sent_epoch: &mut u64,
    ) -> Result<()> {
        let ((focused, epoch), enable_webviews) = {
            let mut state = lock_or_recover(&self.state);
            (state.focus, std::mem::take(&mut state.enable_webviews))
        };
        if epoch != *sent_epoch {
            wire::write_with(
                writer,
                &Request::WindowFocus {
                    focused,
                    epoch,
                    clipboard_transfer: true,
                },
                codec,
            )?;
            *sent_epoch = epoch;
        }
        if enable_webviews {
            wire::write_with(writer, &Request::EnableWebviews, codec)?;
        }
        Ok(())
    }

    /// Send the decision about an offered read. Text larger than one message
    /// goes in consecutive parts on this writer, ahead of later requests.
    fn write_clipboard_reply(&self, writer: &mut impl Write, codec: WireCodec) -> Result<()> {
        let Some((id, text)) = lock_or_recover(&self.state).clipboard_reply.take() else {
            return Ok(());
        };
        let Some(text) = text else {
            return wire::write_with(
                writer,
                &Request::ClipboardReply {
                    id,
                    text: None,
                    part: None,
                },
                codec,
            );
        };
        let mut offset = 0;
        loop {
            let (part, slice) = clipboard_part(id, &text, offset);
            wire::write_with(
                writer,
                &Request::ClipboardReply {
                    id,
                    text: Some(slice.to_owned()),
                    part,
                },
                codec,
            )?;
            offset += slice.len();
            if offset >= text.len() {
                return Ok(());
            }
        }
    }

    fn finish(&self, result: Result<()>) {
        if self.disconnect.close() {
            if let Some(hub) = &self.dnd {
                hub.close();
            }
            if let Err(error) = result {
                lock_or_recover(&self.state).latest = Some(Err(error));
                (self.wake)();
            }
        }
    }
}

/// Sends `Command::KittyDnd` in order with the window's other input.
#[derive(Clone)]
pub(crate) struct DndSender {
    commands: mpsc::SyncSender<Request>,
    disconnect: Arc<Disconnect>,
    data: mpsc::SyncSender<Request>,
}

impl DndSender {
    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, mpsc::Receiver<Request>) {
        let (commands, rx) = mpsc::sync_channel(16);
        let (data, _) = mpsc::sync_channel(16);
        let sender = Self {
            commands,
            disconnect: Arc::new(Disconnect {
                stopped: AtomicBool::new(false),
                cancel: Box::new(|| {}),
            }),
            data,
        };
        (sender, rx)
    }

    pub(crate) fn send(&self, pane: u64, input: DndInput) -> Result<()> {
        self.submit(pane, input, Vec::new())
    }

    pub(crate) fn drop(
        &self,
        pane: u64,
        input: DndInput,
        fallback_paths: Vec<PathBuf>,
    ) -> Result<()> {
        self.submit(pane, input, fallback_paths)
    }

    fn submit(&self, pane: u64, input: DndInput, fallback_paths: Vec<PathBuf>) -> Result<()> {
        ensure!(!self.disconnect.closed(), "session disconnected");
        match self
            .commands
            .try_send(dnd_request(pane, input, fallback_paths))
        {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => bail!("session input queue is full"),
            Err(mpsc::TrySendError::Disconnected(_)) => bail!("session disconnected"),
        }
    }

    /// The file reader can wait for space independently of the UI commands.
    pub(crate) fn send_data(&self, pane: u64, input: DndInput) -> Result<()> {
        ensure!(!self.disconnect.closed(), "session disconnected");
        self.data
            .send(dnd_request(pane, input, Vec::new()))
            .map_err(|_| anyhow::anyhow!("session disconnected"))
    }
}

fn dnd_request(pane: u64, input: DndInput, fallback_paths: Vec<PathBuf>) -> Request {
    Request::Command {
        layout: None,
        command: Command::KittyDnd {
            pane,
            input,
            fallback_paths,
        },
    }
}

pub struct WindowConnection {
    remote: bool,
    pub(crate) local: Option<local::LocalSession>,
    commands: mpsc::SyncSender<Request>,
    window: Arc<WindowWorker>,
    displayed_layout: Cell<Option<u64>>,
    /// Selection commands queued by this window, in request order.
    selections: Cell<u64>,
    adjust_pane: bool,
    orzma_apc: bool,
    pub history: bool,
    pub local_paste: bool,
    _lifetime: ConnectionLifetime,
    dnd_data: mpsc::SyncSender<Request>,
}

impl Drop for WindowConnection {
    fn drop(&mut self) {
        if let Some(hub) = &self.window.dnd {
            hub.close();
        }
    }
}

fn check_program_resume(request: &Request, supported: bool) -> Result<()> {
    match request {
        Request::Create { launch, .. }
        | Request::CreateAuto { launch }
        | Request::Recover { launch, .. }
            if launch.program_resume || !launch.resume_rules.is_empty() => {}
        Request::Command { command, layout } if command.is_program_resume() => {
            ensure!(
                !command.needs_layout() || layout.is_some(),
                "the session layout is updating"
            );
        }
        Request::PaneCommand { command, .. } if command.is_program_resume() => {
            bail!("program decisions require a session window")
        }
        _ => return Ok(()),
    }
    ensure!(
        supported,
        "program resume requires a compatible local session server with workspace storage"
    );
    Ok(())
}

fn changes_selection(request: &Request) -> bool {
    matches!(
        request,
        Request::Command { command, .. } | Request::PaneCommand { command, .. }
            if command.changes_selection()
    )
}

impl WindowConnection {
    pub fn is_remote(&self) -> bool {
        self.remote
    }

    pub(super) fn supports_orzma_apc(&self) -> bool {
        self.orzma_apc
    }

    /// Only an explicit decision in the local window starts SSH page delivery.
    pub fn enable_webviews(&self) -> Result<()> {
        ensure!(self.remote, "local WebViews already enabled");
        ensure!(!self.window.disconnect.closed(), "session disconnected");
        // Consent is a one-off decision. The next input or poll carries it
        // even if every slot in the bounded input queue is occupied.
        lock_or_recover(&self.window.state).enable_webviews = true;
        Ok(())
    }

    pub fn webview(&self, request: wire::PageRequest) -> Result<()> {
        self.commands
            .try_send(Request::Webview(request))
            .map_err(|_| anyhow::anyhow!("session page request queue unavailable"))
    }

    pub fn take_event_gap(&self) -> bool {
        lock_or_recover(&self.window.state).take_event_gap()
    }

    pub fn take_webview(&self) -> Option<wire::WindowPush> {
        let mut state = lock_or_recover(&self.window.state);
        let push = state.pushes.pop_front()?;
        state.push_bytes -= push.cost();
        Some(push)
    }

    pub fn refresh(&self) {
        // A full queue still reaches the next scheduled poll.
        let _ = self.commands.try_send(Request::Poll { after: None });
    }

    pub fn take_copied_output(&self) -> Option<String> {
        lock_or_recover(&self.window.state).copied.take()
    }

    pub fn take_clipboard(&self) -> Option<String> {
        let mut state = lock_or_recover(&self.window.state);
        let clipboard = state.clipboard.take()?;
        let (focused, epoch) = state.focus;
        (focused && epoch == clipboard.epoch).then_some(clipboard.text)
    }

    /// The latest OSC 52 query offered to this window. A newer offer replaces
    /// an undecided one; the server has already released the older query.
    pub fn take_clipboard_read(&self) -> Option<ClipboardReadPrompt> {
        lock_or_recover(&self.window.state).clipboard_read.take()
    }

    /// Called after presenting the pane. Ordinary frame replacements don't
    /// consume a prompt and a prompt-only response wakes the window too.
    pub fn link_at(&self, point: wire::LinkPoint) -> bool {
        self.local.is_some() && self.try_send(Request::LinkAt(point)).is_ok()
    }

    pub fn take_link(&self) -> Option<wire::LinkResult> {
        lock_or_recover(&self.window.state).link.take()
    }

    pub fn take_program_prompt(&self) -> Option<wire::ProgramPrompt> {
        lock_or_recover(&self.window.state).program_prompt.take()
    }

    /// A native dialog may have held up rendering while the reader kept polling.
    pub fn program_prompt_current(&self, prompt: &wire::ProgramPrompt) -> bool {
        let state = lock_or_recover(&self.window.state);
        if !state.focus.0
            || self.window.disconnect.closed()
            || state.program_prompt.is_some()
            || state.needs_page_drain()
        {
            return false;
        }
        match &state.latest {
            None => self.displayed_layout.get() == Some(prompt.layout),
            Some(Ok(WindowUpdate::Snapshot(snapshot))) => {
                snapshot.layout_revision == prompt.layout
                    && snapshot.active == prompt.pane
                    && snapshot.dormant.iter().any(|pane| {
                        pane.id == prompt.pane && pane.state == wire::DormantState::ResumePending
                    })
            }
            _ => false,
        }
    }

    /// Answer an offered query with clipboard text, or deny it with `None`.
    pub fn answer_clipboard_read(&self, id: u64, text: Option<String>) {
        // The writer sends this within one poll interval.
        lock_or_recover(&self.window.state).clipboard_reply = Some((id, text));
    }

    pub fn take_notice(&self) -> Option<String> {
        lock_or_recover(&self.window.state).notice.take()
    }

    pub fn take_update(&self) -> Option<Result<WindowUpdate>> {
        let mut state = lock_or_recover(&self.window.state);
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
        lock_or_recover(&self.window.state).taken_selections != self.selections.get()
    }

    pub fn focus(&self, focused: bool) -> Result<()> {
        self.track_focus(focused, false)
    }

    /// Reassert native focus before an owner command following a modal dialog.
    pub(super) fn refresh_focus(&self, focused: bool) -> Result<()> {
        self.track_focus(focused, true)
    }

    fn track_focus(&self, focused: bool, refresh: bool) -> Result<()> {
        // The current focus guards received clipboard writes immediately. The
        // writer sends this same state when it reaches the next poll or input.
        let mut state = lock_or_recover(&self.window.state);
        let (was_focused, epoch) = state.focus;
        if refresh || was_focused != focused {
            state.focus = (focused, epoch.wrapping_add(1));
        }
        ensure!(!self.window.disconnect.closed(), "session disconnected");
        Ok(())
    }

    pub fn send(&self, command: Command) -> Result<()> {
        if matches!(&command, Command::SetOrzmaApc { .. }) {
            ensure!(self.orzma_apc, "Orzma APC is not available in this session");
        }
        let layout = if command.needs_layout() {
            self.displayed_layout.get()
        } else {
            None
        };
        self.try_send(Request::Command { layout, command })
    }

    /// Whether the server can move one pane's divider directly.
    pub fn supports_adjust_pane(&self) -> bool {
        self.adjust_pane
    }

    pub fn send_from_pane(&self, pane_id: u64, command: Command) -> Result<()> {
        self.try_send(Request::PaneCommand { pane_id, command })
    }

    /// A sender for drag and drop requests, usable off the UI thread.
    pub(crate) fn dnd_sender(&self) -> DndSender {
        DndSender {
            commands: self.commands.clone(),
            disconnect: self.window.disconnect.clone(),
            data: self.dnd_data.clone(),
        }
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
        check_program_resume(&request, self.window.program_resume)?;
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
