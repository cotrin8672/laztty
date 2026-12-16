use laztty_core::lock_or_recover;
mod clipboard;
mod dnd;
mod input;
mod launch;
mod output_wake;
pub(crate) mod persistence;
mod recovery;
mod resume;
mod session;
pub(crate) mod shell_job;
mod shutdown;
mod surface;
#[cfg(test)]
pub(crate) mod tests;
mod view;
mod window;

use crate::{
    session_pipe::{self, Access, Pipe, Scope},
    session_wire::{self as wire, Command, Launch, Reply, Request, WheelScroll},
};
use anyhow::{Context, Result, bail, ensure};
use laztty_core::TerminalSession;
use laztty_session::{Multiplexer, TerminalSlot, ValidatedMux};
use output_wake::{OutputWake, SessionKey, Wake};
use recovery::RecoveryFeatures;
use session::Session;

use std::sync as output_sync;
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const NAMED_PANE_ENV: [&str; 4] = [
    "LAZTTY_EXE",
    "LAZTTY_SESSION",
    "LAZTTY_SESSION_ID",
    "LAZTTY_PANE_ID",
];

const GUEST_REQUEST_DENIED: &str = "this request requires the session server's Windows logon";

type SessionMux = Multiplexer<PaneSlot>;

/// A restored layout owns a slot even before a PTY exists for it.
enum PaneSlot {
    Dormant,
    Running(Box<TerminalSession>),
}

impl TerminalSlot for PaneSlot {
    fn terminal(&self) -> Option<&TerminalSession> {
        match self {
            Self::Dormant => None,
            Self::Running(terminal) => Some(terminal),
        }
    }
}

impl PaneSlot {
    fn available(&self) -> bool {
        self.terminal().is_none_or(|terminal| !terminal.exited())
    }
}

enum NewName {
    Explicit(String),
    Automatic,
}

#[cfg(test)]
impl From<&str> for NewName {
    fn from(name: &str) -> Self {
        Self::Explicit(name.into())
    }
}

enum Slot {
    Starting(u64),
    Running(Arc<Session>),
}

impl Slot {
    fn id(&self) -> u64 {
        match self {
            Self::Starting(id) => *id,
            Self::Running(session) => session.key().id,
        }
    }
}

struct Server {
    frozen: std::sync::atomic::AtomicBool,
    elevated: fn() -> std::io::Result<bool>,
    scope: Scope,
    store: Option<persistence::Store>,
    build: String,
    instance: String,
    sessions: Mutex<BTreeMap<Arc<str>, Slot>>,
    next_session: AtomicU64,
    next_attachment: AtomicU64,
    output: mpsc::Sender<Arc<OutputWake>>,
}

pub(crate) fn ordinary_resume_supported() -> bool {
    matches!(resume::elevated(), Ok(false))
}

fn optional_store(
    scope: Scope,
    open: impl FnOnce() -> Result<persistence::Store>,
) -> Option<persistence::Store> {
    if scope != Scope::Logon {
        return None;
    }
    match open() {
        Ok(store) => Some(store),
        Err(err) => {
            tracing::warn!("workspace storage unavailable: {err:#}");
            None
        }
    }
}

pub(crate) fn run(scope: Scope) -> Result<()> {
    let image = session_pipe::VerifiedImage::current(scope)?;
    let build = session_pipe::build_id()?;
    let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let (output, ready) = mpsc::channel();
    let instance = format!("{}-{started:x}", std::process::id());
    let store = optional_store(scope, || persistence::Store::local(&build, &instance));
    let server = Arc::new(Server {
        elevated: resume::elevated,
        frozen: Default::default(),
        scope,
        store,
        build,
        instance,
        sessions: Mutex::default(),
        next_session: AtomicU64::new(1),
        next_attachment: AtomicU64::new(1),
        output,
    });
    if scope == Scope::Logon {
        shutdown::listen(&server)?;
        if server.store.is_some() {
            start_maintenance(&server);
        }
    }
    let weak = Arc::downgrade(&server);
    thread::Builder::new()
        .name("session output".into())
        .spawn(move || {
            for event in ready {
                let Some(server) = weak.upgrade() else { break };
                server.output_ready(&event);
            }
        })?;
    let registration = server.instance.clone();
    session_pipe::listen(
        scope,
        &registration,
        image,
        move |mut pipe, access, peer_pid| {
            let _ = server.serve(&mut pipe, scope, access, peer_pid);
        },
    )
}

// Never hold up pipe registration on a scan of previous installations.
// A long-lived server also needs to expire workspaces after the grace period.
fn start_maintenance(server: &Arc<Server>) {
    let weak = Arc::downgrade(server);
    let task = thread::Builder::new()
        .name("workspace maintenance".into())
        .spawn(move || {
            loop {
                let Some(server) = weak.upgrade() else { break };
                let Some(store) = &server.store else { break };
                if let Err(error) = store.prune_automatic() {
                    tracing::warn!("automatic workspace cleanup skipped: {error:#}");
                } else if let Err(error) = session_pipe::generations::retire_unused() {
                    tracing::warn!("runtime cleanup skipped: {error:#}");
                }
                drop(server);
                thread::sleep(std::time::Duration::from_hours(24));
            }
        });
    if let Err(error) = task {
        tracing::warn!("could not start workspace maintenance: {error}");
    }
}

impl Server {
    fn running_names(&self) -> Vec<String> {
        // Taking a live lock may wait for a PTY. Do not hold the registry
        // while checking whether each reserved name still accepts views.
        let sessions: Vec<_> = lock_or_recover(&self.sessions)
            .values()
            .filter_map(|slot| match slot {
                Slot::Running(session) => Some(session.clone()),
                Slot::Starting(_) => None,
            })
            .collect();
        sessions
            .into_iter()
            .filter(|session| session.is_running())
            .map(|session| session.key().name.to_string())
            .collect()
    }

    fn output_ready(&self, event: &OutputWake) {
        event.drain(|key| {
            if let Ok(session) = self.get(&key.name)
                && session.key().id == key.id
                && session.output_ready()
            {
                self.remove(key);
            }
        });
    }

    fn serve(&self, pipe: &mut Pipe, scope: Scope, access: Access, peer_pid: u32) -> Result<()> {
        let (version, build, access, large_views, binary_wire, recovery, program_resume) =
            match wire::read(pipe)? {
                Request::ShellJob { id, path }
                    if scope == Scope::Logon && access == Access::Owner =>
                {
                    return shell_job::serve(pipe, peer_pid, id, path);
                }
                Request::Hello {
                    version,
                    build,
                    large_views,
                    binary_wire,
                    workspace_recovery,
                    program_resume,
                } => (
                    version,
                    build,
                    access,
                    large_views,
                    binary_wire,
                    workspace_recovery,
                    program_resume,
                ),
                Request::BridgeHello {
                    version,
                    build,
                    large_views,
                    binary_wire,
                } if scope == Scope::SshShare => (
                    version,
                    build,
                    Access::Guest,
                    large_views,
                    binary_wire,
                    false,
                    false,
                ),
                _ => {
                    wire::write(pipe, &Reply::Error("session handshake required".into()))?;
                    return Ok(());
                }
            };
        if version != wire::VERSION || build != self.build {
            wire::write(pipe, &Reply::Error("incompatible session server".into()))?;
            return Ok(());
        }
        let binary_wire = binary_wire && large_views;
        let mut features = if access == Access::Guest {
            Vec::new()
        } else {
            vec![
                wire::FEATURE_KITTY_DND.into(),
                wire::FEATURE_ADJUST_PANE.into(),
                wire::FEATURE_LOCAL_SESSION.into(),
            ]
        };
        features.push(wire::FEATURE_HISTORY.into());
        let recovery = RecoveryFeatures::negotiate(
            scope,
            access,
            self.store.is_some(),
            recovery,
            program_resume,
            &mut features,
        );
        if scope == Scope::Logon && access == Access::Owner {
            features.push(wire::FEATURE_LOCAL_PASTE.into());
        }
        if binary_wire {
            features.push(wire::FEATURE_BINARY_WIRE.into());
            features.push(wire::FEATURE_CELL_DELTAS.into());
        }
        wire::write(
            pipe,
            &Reply::Hello {
                version: wire::VERSION,
                build: self.build.clone(),
                instance: self.instance.clone(),
                server_pid: std::process::id(),
                // Guests cannot exchange files with the owner's desktop.
                features,
            },
        )?;
        let codec = if binary_wire {
            wire::WireCodec::Binary
        } else {
            wire::WireCodec::Json
        };
        let mut attachment = None;
        loop {
            let request = wire::read_with(pipe, codec)?;
            if matches!(request, Request::StartWindow)
                && let Some(attachment) = &attachment
            {
                wire::write_with(pipe, &Reply::Ok, codec)?;
                return self.serve_window(pipe, attachment, access, large_views, codec);
            }
            let reply = if access == Access::Guest && !guest_can_request(&request) {
                Reply::Error(GUEST_REQUEST_DENIED.into())
            } else {
                self.request_as(&mut attachment, request, peer_pid, recovery, access)
                    .unwrap_or_else(|error| Reply::Error(format!("{error:#}")))
            };
            if matches!(reply, Reply::Snapshot(_)) {
                if large_views {
                    wire::write_view_with(pipe, &reply, codec)?;
                } else {
                    wire::write_legacy_view(pipe, reply, |reply| reply)?;
                }
            } else {
                wire::write_with(pipe, &reply, codec)?;
            }
        }
    }

    #[cfg(test)]
    fn request(
        &self,
        attachment: &mut Option<Attachment>,
        request: Request,
        peer_pid: u32,
    ) -> Result<Reply> {
        self.request_with_features(attachment, request, peer_pid, RecoveryFeatures::default())
    }

    #[cfg(test)]
    fn request_with_features(
        &self,
        attachment: &mut Option<Attachment>,
        request: Request,
        peer_pid: u32,
        recovery: RecoveryFeatures,
    ) -> Result<Reply> {
        self.request_as(attachment, request, peer_pid, recovery, Access::Owner)
    }

    fn request_as(
        &self,
        attachment: &mut Option<Attachment>,
        request: Request,
        peer_pid: u32,
        recovery: RecoveryFeatures,
        access: Access,
    ) -> Result<Reply> {
        recovery.check(&request)?;
        match request {
            Request::ListRecoverable | Request::Recover { .. } | Request::Discard { .. } => {
                ensure!(
                    recovery.workspace,
                    "workspace-recovery-v1 requires a local owner connection and enabled storage"
                );
                self.recovery_request(attachment, request)
            }
            Request::Hello { .. } | Request::BridgeHello { .. } | Request::ShellJob { .. } => {
                bail!("session handshake already completed")
            }
            Request::StartWindow => bail!("attach to a session before starting a window"),
            Request::PollCells { .. } => {
                bail!("start a session window before requesting cell deltas")
            }
            Request::EnableWebviews | Request::Webview(_) => {
                bail!("start a session window before using WebViews")
            }
            Request::LinkAt(_) => bail!("start a session window before querying a link"),
            Request::WindowFocus { .. } | Request::ClipboardReply { .. } => {
                bail!("start a session window before sending focus or clipboard replies")
            }
            Request::List => Ok(Reply::Sessions(self.running_names())),
            Request::Create { name, launch } => {
                *attachment = Some(self.create(NewName::Explicit(name), launch, None)?);
                Ok(Reply::Ok)
            }
            Request::CreateAuto { launch } => {
                ensure!(
                    self.scope == Scope::Logon,
                    "automatic names require a local session"
                );
                *attachment = Some(self.create(NewName::Automatic, launch, None)?);
                Ok(Reply::Ok)
            }
            Request::Attach { name } => {
                let session = self.get(&name)?;
                ensure!(
                    recovery.program || !session.has_pending_program(),
                    "update laztty to view saved program choices"
                );
                *attachment = Some(self.attach_as(session, recovery.workspace, access)?);
                Ok(Reply::Ok)
            }
            Request::AttachedSession => {
                let session = &attachment.as_ref().context("no attached session")?.session;
                Ok(Reply::AttachedSession {
                    name: session.key().name.to_string(),
                    id: session.id().into(),
                    ssh_share: self.scope == Scope::SshShare,
                })
            }
            Request::WatchShellEvents(filter) => {
                let attachment = attachment
                    .as_ref()
                    .context("attach to a session before watching user variables")?;
                attachment
                    .session
                    .watch_shell_events(attachment.id, filter)?;
                Ok(Reply::Ok)
            }
            Request::WatchView { hwnd } => {
                let attachment = attachment
                    .as_ref()
                    .context("attach to a session before watching its updates")?;
                attachment
                    .session
                    .watch_view(attachment.id, hwnd, peer_pid)?;
                Ok(Reply::Ok)
            }
            Request::Close { name } => {
                let session = self.get(&name)?;
                session.close()?;
                self.remove(session.key());
                Ok(Reply::Ok)
            }
            Request::Control {
                name,
                session_id,
                operation,
            } => {
                let session = self.get(&name)?;
                ensure!(
                    session_id.as_deref().is_none_or(|id| id == session.id()),
                    "session {name:?} has been replaced"
                );
                Ok(Reply::Controlled(session.control(operation)?))
            }
            Request::Poll { after } => attachment
                .as_ref()
                .context("attach to a session before polling")?
                .poll(after),
            Request::Scroll {
                after,
                layout,
                scroll,
            } => attachment
                .as_ref()
                .context("attach to a session before scrolling")?
                .scroll(after, layout, scroll),
            Request::Command { layout, command } => self.command(
                attachment
                    .as_ref()
                    .context("attach to a session before sending commands")?,
                layout,
                None,
                command,
            ),
            Request::PaneCommand { pane_id, command } => self.command(
                attachment
                    .as_ref()
                    .context("attach to a session before sending commands")?,
                None,
                Some(pane_id),
                command,
            ),
        }
    }

    fn command(
        &self,
        attachment: &Attachment,
        layout: Option<u64>,
        source: Option<u64>,
        command: Command,
    ) -> Result<Reply> {
        ensure!(
            self.scope == Scope::Logon || !matches!(command, Command::PasteClipboard),
            "desktop clipboard paste is local only"
        );
        let (reply, ended) = attachment
            .session
            .command(attachment.id, layout, source, command)?;
        if ended {
            self.remove(attachment.session.key());
        }
        Ok(reply)
    }

    fn get(&self, name: &str) -> Result<Arc<Session>> {
        match lock_or_recover(&self.sessions).get(name) {
            Some(Slot::Running(session)) => Ok(session.clone()),
            Some(Slot::Starting(_)) => bail!("session {name:?} is still starting"),
            None => bail!("session {name:?} is unavailable"),
        }
    }

    fn reserve(&self, name: NewName) -> Result<SessionKey> {
        if let NewName::Explicit(name) = &name {
            ensure!(
                !name.trim().is_empty() && !name.chars().any(char::is_control),
                "invalid session name"
            );
        }
        let mut sessions = lock_or_recover(&self.sessions);
        ensure!(
            !self.frozen.load(Ordering::Acquire),
            "server is shutting down"
        );
        loop {
            let id = next_id(&self.next_session)?;
            // Include the instance so names from a previous run can still be recovered.
            let candidate: Arc<str> = match &name {
                NewName::Explicit(name) => name.as_str().into(),
                NewName::Automatic => format!("session-{}-{id}", self.instance).into(),
            };
            if let Entry::Vacant(entry) = sessions.entry(candidate.clone()) {
                entry.insert(Slot::Starting(id));
                return Ok(SessionKey {
                    name: candidate,
                    id,
                });
            }
            if let NewName::Explicit(name) = name {
                bail!("session {name:?} already exists");
            }
        }
    }

    fn create(
        &self,
        name: NewName,
        launch: Launch,
        layout: Option<ValidatedMux<()>>,
    ) -> Result<Attachment> {
        let automatic = matches!(name, NewName::Automatic);
        self.open_session(
            name,
            launch,
            |name| {
                let writer = self
                    .store
                    .as_ref()
                    .map(|store| {
                        if automatic {
                            store.create_auto(name)
                        } else {
                            store.create(name)
                        }
                    })
                    .transpose()?;
                Ok((layout, writer))
            },
            false,
        )
    }

    fn open_session(
        &self,
        name: NewName,
        launch: Launch,
        prepare: impl FnOnce(&str) -> Result<(Option<ValidatedMux<()>>, Option<persistence::Writer>)>,
        recovered: bool,
    ) -> Result<Attachment> {
        let key = self.reserve(name)?;
        let wake = Wake::new(key.clone(), self.output.clone());
        let opened = (|| {
            let id = format!("{}-{}", self.instance, key.id);
            let (layout, writer) = prepare(&key.name)?;
            let policy = resume::Policy::with_elevation(
                self.scope,
                launch.program_resume,
                writer.is_some(),
                self.elevated,
            );
            let session = Arc::new(Session::open(
                wake.clone(),
                id,
                launch,
                session::Services {
                    resume: policy,
                    clipboard: clipboard::Clipboard::new(self.scope),
                },
                layout,
                writer,
                recovered,
            )?);
            let attachment = self.attach(session.clone(), true)?;
            if recovered {
                session.prepare_recovery()?;
            }
            session.save_initial()?;
            {
                let mut sessions = lock_or_recover(&self.sessions);
                // Once durable, even a session started during a query must be
                // discoverable on cancellation. A late publication stays dirty.
                if self.frozen.load(Ordering::Acquire) {
                    session.freeze();
                }
                sessions.insert(key.name.clone(), Slot::Running(session.clone()));
            }
            if recovered {
                session.start_visible();
            }
            // A fast child can notify before its mux has been registered.
            wake.ready();
            Ok(attachment)
        })();
        if opened.is_err() {
            self.remove(&key);
        }
        opened
    }

    fn attach(&self, session: Arc<Session>, recovery: bool) -> Result<Attachment> {
        self.attach_as(session, recovery, Access::Owner)
    }

    fn attach_as(
        &self,
        session: Arc<Session>,
        recovery: bool,
        access: Access,
    ) -> Result<Attachment> {
        let id = next_id(&self.next_attachment)?;
        session.attach(id, recovery, access)?;
        Ok(Attachment { id, session })
    }

    fn remove(&self, key: &SessionKey) {
        let mut sessions = lock_or_recover(&self.sessions);
        if sessions
            .get(&key.name)
            .is_some_and(|slot| slot.id() == key.id)
        {
            sessions.remove(&key.name);
        }
    }
}

fn guest_can_request(request: &Request) -> bool {
    match request {
        Request::List
        | Request::Attach { .. }
        | Request::WatchShellEvents(_)
        | Request::StartWindow
        | Request::EnableWebviews
        | Request::Webview(_)
        | Request::WindowFocus { .. }
        // Clipboard text from the window is input the window could also paste.
        | Request::ClipboardReply { .. }
        | Request::Poll { .. }
        | Request::PollCells { .. }
        | Request::Scroll { .. } => true,
        Request::Command {
            command: Command::Open { argv, cwd, .. },
            ..
        }
        | Request::PaneCommand {
            command: Command::Open { argv, cwd, .. },
            ..
        } => argv.is_empty() && cwd.is_none(),
        Request::Command { command, .. } | Request::PaneCommand { command, .. } => matches!(
            command,
            Command::Resize { .. }
                | Command::Input { .. }
                | Command::FocusPane(_)
                | Command::FocusDirection(_)
                | Command::FocusTab(_)
                | Command::RelativeTab(_)
                | Command::NewTab
                | Command::Split(_)
                | Command::Adjust { .. }
                | Command::AdjustPane { .. }
                | Command::ClosePane(_)
                | Command::CloseTab { .. }
                | Command::TakeSize
                | Command::CopyOutput { .. }
                | Command::History { .. }
        ),
        _ => false,
    }
}

fn next_id(counter: &AtomicU64) -> Result<u64> {
    let mut id = counter.load(Ordering::Relaxed);
    loop {
        let next = id
            .checked_add(1)
            .context("session identifier space exhausted")?;
        match counter.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(id),
            Err(current) => id = current,
        }
    }
}

struct Attachment {
    id: u64,
    session: Arc<Session>,
}

impl Attachment {
    fn poll(&self, after: Option<u64>) -> Result<Reply> {
        self.session.poll(self.id, after, None)
    }

    fn scroll(&self, after: Option<u64>, layout: u64, scroll: WheelScroll) -> Result<Reply> {
        self.session.poll(self.id, after, Some((layout, scroll)))
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.session.detach(self.id);
    }
}
