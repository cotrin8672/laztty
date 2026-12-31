use crate::lock_or_recover;
mod clipboard;
mod dnd;
mod input;
mod launch;
use crate::{persistence, session_wire::NAMED_PANE_ENV};
mod quic;
mod recovery;
mod registry;
mod resume;
mod session;
mod shell_job;
mod shutdown;
mod surface;
#[cfg(test)]
pub(crate) mod tests;
mod view;
mod window;

use crate::output_wake::{OutputWake, SessionKey, Wake};
use crate::{
    session_pipe::{self, Access, Pipe, Scope},
    session_wire::{self as wire, Command, Launch, Reply, Request},
};
use anyhow::{Context, Result, bail, ensure};
use laztty_core::TerminalSession;
use laztty_session::{Multiplexer, TerminalSlot, ValidatedMux};
use session::Session;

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
    Shared(String, std::net::SocketAddr),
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

type Cancel = Arc<dyn Fn() + Send + Sync>;
struct RemoteView {
    window: [u8; 16],
    attempt: u64,
    cancel: Cancel,
}

struct Server {
    quic: Mutex<quic::Registry>,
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
    let build = session_pipe::build_id()?;
    let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let (output, ready) = mpsc::channel();
    let instance = format!("{}-{started:x}", std::process::id());
    let store = optional_store(scope, || persistence::Store::local(&build, &instance));
    let server = Arc::new(Server {
        quic: Default::default(),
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
    lock_or_recover(&server.quic).owner = Arc::downgrade(&server);
    let shutdown = if scope == Scope::Logon {
        if server.store.is_some() {
            start_maintenance(&server);
        }
        Some(shutdown::listen(&server)?)
    } else {
        None
    };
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
        move || {
            shutdown
                .as_ref()
                .context("save and exit requires a local logon server")?
                .save_and_exit()
        },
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
        let (version, build, bridge) = match wire::read(pipe)? {
            Request::ShellJob { id, path } if scope == Scope::Logon && access == Access::Owner => {
                return shell_job::serve(pipe, peer_pid, id, path);
            }
            Request::Hello { version, build } => (version, build, false),
            Request::BridgeHello { version, build } if scope == Scope::SshShare => {
                (version, build, true)
            }
            _ => return wire::write(pipe, &Reply::Error("session handshake required".into())),
        };
        if let Err(error) = wire::check_protocol(version, &build, &self.build) {
            return wire::write(pipe, &Reply::Error(error.to_string()));
        }
        // Pipe authentication, not a field supplied by the client, grants local OS access.
        let host_desktop = !bridge && access == Access::Owner;
        wire::write(
            pipe,
            &Reply::Hello {
                version: wire::VERSION,
                build: self.build.clone(),
                instance: self.instance.clone(),
                server_pid: std::process::id(),
                host_desktop,
            },
        )?;
        let codec = wire::WireCodec::Binary;
        let mut attachment = None;
        let mut offer = quic::OfferGuard::new(self);
        loop {
            let request = wire::read_with(pipe, codec)?;
            if offer.revoke().is_err() {
                // A consumed offer cannot fall back on the same bridge.
                return wire::write_with(pipe, &Reply::RetryQuic, codec);
            }
            if matches!(request, Request::StartWindow)
                && let Some(attachment) = &attachment
            {
                wire::write_with(pipe, &Reply::Ok, codec)?;
                return self.serve_window(pipe, attachment);
            }
            let reply = match request {
                Request::PrepareQuic { name, expected_id } if bridge && attachment.is_none() => {
                    offer.prepare(&name, expected_id.as_deref())
                }
                Request::AttachRemote(args) if bridge && attachment.is_none() => {
                    let stream = pipe.clone();
                    self.attach_remote(&mut attachment, args, Arc::new(move || stream.cancel()))
                }
                _ => self.request_as(&mut attachment, request, peer_pid, host_desktop),
            }
            .unwrap_or_else(|error| Reply::Error(format!("{error:#}")));
            wire::write_with(pipe, &reply, codec)?;
        }
    }

    #[cfg(test)]
    fn request(
        &self,
        attachment: &mut Option<Attachment>,
        request: Request,
        peer_pid: u32,
    ) -> Result<Reply> {
        self.request_as(attachment, request, peer_pid, true)
    }

    fn request_as(
        &self,
        attachment: &mut Option<Attachment>,
        request: Request,
        peer_pid: u32,
        host_desktop: bool,
    ) -> Result<Reply> {
        let local_workspace = self.scope == Scope::Logon && host_desktop;
        if matches!(&request, Request::Command { command, .. } | Request::PaneCommand { command, .. } if command.is_program_resume())
        {
            bail!("program decisions require a session window");
        }
        match request {
            Request::ListRecoverable | Request::Recover { .. } | Request::Discard { .. } => {
                ensure!(
                    local_workspace,
                    "workspace recovery requires a local owner connection"
                );
                self.recovery_request(attachment, request)
            }
            Request::Hello { .. } | Request::BridgeHello { .. } | Request::ShellJob { .. } => {
                bail!("session handshake already completed")
            }
            Request::StartWindow => bail!("attach to a session before starting a window"),
            Request::Webview(_) => {
                bail!("start a session window before using WebViews")
            }
            Request::LinkAt(_) => bail!("start a session window before querying a link"),
            Request::WindowFocus { .. } | Request::ClipboardReply { .. } => {
                bail!("start a session window before sending focus or clipboard replies")
            }
            Request::List => Ok(Reply::Sessions(self.running_names())),
            Request::AttachRemote(_) | Request::PrepareQuic { .. } => bail!("SSH bridge required"),
            Request::CreateShared {
                name,
                launch,
                listen,
            } => {
                ensure!(
                    host_desktop && self.scope == Scope::SshShare,
                    "shared server owner required"
                );
                *attachment = Some(self.create(NewName::Shared(name, listen), launch, None)?);
                Ok(Reply::Ok)
            }
            Request::Create { name, launch } => {
                // A new session carries the host's complete shell settings, unlike
                // an Open or Control action within an existing shared session.
                ensure!(host_desktop, "creating a session requires the host desktop");
                *attachment = Some(self.create(NewName::Explicit(name), launch, None)?);
                Ok(Reply::Ok)
            }
            Request::CreateAuto { launch } => {
                ensure!(
                    self.scope == Scope::Logon && host_desktop,
                    "automatic names require a local session"
                );
                *attachment = Some(self.create(NewName::Automatic, launch, None)?);
                Ok(Reply::Ok)
            }
            Request::Attach { name } => {
                let session = self.get(&name)?;
                *attachment = Some(self.attach_as(
                    session,
                    local_workspace && self.store.is_some(),
                    host_desktop,
                )?);
                Ok(Reply::Ok)
            }
            Request::ListViews { .. }
            | Request::InvokeView { .. }
            | Request::ViewActionResult { .. } => self.view_request(request, local_workspace),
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
                // This HWND identifies an actual window on the host, not a
                // network view. watch_view also checks its process owner.
                ensure!(
                    host_desktop,
                    "watching a native window requires the host desktop"
                );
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
                let session = self.get_checked(&name, session_id.as_deref())?;
                let reply = session.control(operation)?;
                if matches!(
                    reply,
                    crate::session_wire::ControlReply::Closed {
                        session_ended: true
                    }
                ) {
                    self.remove(session.key());
                }
                Ok(Reply::Controlled(reply))
            }
            Request::PollImages { .. } | Request::PollCells { .. } | Request::Scroll { .. } => {
                bail!("start a session window before requesting a view")
            }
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
        ensure!(
            attachment.host_desktop || !matches!(command, Command::KittyDnd { .. }),
            "native drag and drop requires the host desktop"
        );
        let (reply, ended) = attachment
            .session
            .command(attachment.id, layout, source, command)?;
        if ended {
            self.remove(attachment.session.key());
        }
        Ok(reply)
    }

    fn get_checked(&self, name: &str, expected: Option<&str>) -> Result<Arc<Session>> {
        let session = self.get(name)?;
        ensure!(
            expected.is_none_or(|id| id == session.id()),
            "session {name:?} has been replaced"
        );
        Ok(session)
    }

    fn get(&self, name: &str) -> Result<Arc<Session>> {
        match lock_or_recover(&self.sessions).get(name) {
            Some(Slot::Running(session)) => Ok(session.clone()),
            Some(Slot::Starting(_)) => bail!("session {name:?} is still starting"),
            None => bail!("session {name:?} is unavailable"),
        }
    }

    fn reserve(&self, name: NewName) -> Result<SessionKey> {
        if let NewName::Explicit(name) | NewName::Shared(name, _) = &name {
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
                NewName::Explicit(name) | NewName::Shared(name, _) => name.as_str().into(),
                NewName::Automatic => format!("session-{}-{id}", self.instance).into(),
            };
            if let Entry::Vacant(entry) = sessions.entry(candidate.clone()) {
                if let NewName::Shared(_, addr) = &name {
                    lock_or_recover(&self.quic).reserve(*addr, id)?;
                }
                entry.insert(Slot::Starting(id));
                return Ok(SessionKey {
                    name: candidate,
                    id,
                });
            }
            if let NewName::Explicit(name) | NewName::Shared(name, _) = name {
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
        let mut launch = launch;
        if self.store.is_none() {
            launch.program_resume = false;
            launch.resume_auto = false;
        }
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
                    scope: self.scope,
                    resume: policy,
                    clipboard: clipboard::Clipboard::new(self.scope),
                },
                layout,
                writer,
                recovered,
            )?);
            let attachment = self.attach_as(session.clone(), true, true)?;
            if recovered {
                session.prepare_recovery()?;
            }
            session.save_initial()?;
            self.publish(&key, &session);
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

    #[cfg(test)]
    fn attach(&self, session: Arc<Session>, recovery: bool) -> Result<Attachment> {
        self.attach_as(session, recovery, true)
    }

    fn attach_as(
        &self,
        session: Arc<Session>,
        recovery: bool,
        host_desktop: bool,
    ) -> Result<Attachment> {
        let id = next_id(&self.next_attachment)?;
        session.attach(id, recovery, host_desktop)?;
        Ok(Attachment {
            id,
            session,
            host_desktop,
        })
    }

    fn attach_remote(
        &self,
        slot: &mut Option<Attachment>,
        args: wire::RemoteAttach,
        cancel: Cancel,
    ) -> Result<Reply> {
        ensure!(
            self.scope == Scope::SshShare && slot.is_none(),
            "shared session required"
        );
        let session = self.get_checked(&args.name, args.expected_id.as_deref())?;
        let id = next_id(&self.next_attachment)?;
        session.attach_view(
            id,
            false,
            false,
            Some(RemoteView {
                window: args.window,
                attempt: args.attempt,
                cancel,
            }),
            args.preferred_pane,
        )?;
        let reply = Reply::AttachedSession {
            name: args.name,
            id: session.id().into(),
            ssh_share: true,
        };
        *slot = Some(Attachment {
            id,
            session,
            host_desktop: false,
        });
        Ok(reply)
    }

    fn remove(&self, key: &SessionKey) {
        let mut sessions = lock_or_recover(&self.sessions);
        if sessions
            .get(&key.name)
            .is_some_and(|slot| slot.id() == key.id)
        {
            sessions.remove(&key.name);
            if self.scope == Scope::SshShare {
                lock_or_recover(&self.quic).remove(key.id);
            }
        }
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
    host_desktop: bool,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.session.detach(self.id);
    }
}
