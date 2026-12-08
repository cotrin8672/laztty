mod clipboard;
mod input;
mod launch;
mod output_wake;
mod session;
#[cfg(test)]
mod tests;
mod view;
mod window;

use crate::{
    session_pipe::{self, Pipe},
    session_wire::{self as wire, Command, Launch, Reply, Request, WheelScroll},
};
use anyhow::{Context, Result, bail, ensure};
use output_wake::{OutputWake, SessionKey, Wake};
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
    build: String,
    instance: String,
    sessions: Mutex<BTreeMap<Arc<str>, Slot>>,
    next_session: AtomicU64,
    next_attachment: AtomicU64,
    output: mpsc::Sender<Arc<OutputWake>>,
}

pub(crate) fn run() -> Result<()> {
    let build = session_pipe::build_id()?;
    let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let (output, ready) = mpsc::channel();
    let server = Arc::new(Server {
        build,
        instance: format!("{}-{started:x}", std::process::id()),
        sessions: Mutex::default(),
        next_session: AtomicU64::new(1),
        next_attachment: AtomicU64::new(1),
        output,
    });
    let weak = Arc::downgrade(&server);
    thread::Builder::new()
        .name("session output".into())
        .spawn(move || {
            for event in ready {
                let Some(server) = weak.upgrade() else { break };
                server.output_ready(&event);
            }
        })?;
    session_pipe::listen(move |mut pipe| {
        let _ = server.serve(&mut pipe);
    })
}

impl Server {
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

    fn serve(&self, pipe: &mut Pipe) -> Result<()> {
        let Request::Hello { version, build } = wire::read(pipe)? else {
            wire::write(pipe, &Reply::Error("session handshake required".into()))?;
            return Ok(());
        };
        if version != wire::VERSION || build != self.build {
            wire::write(pipe, &Reply::Error("incompatible session server".into()))?;
            return Ok(());
        }
        wire::write(
            pipe,
            &Reply::Hello {
                version: wire::VERSION,
                build: self.build.clone(),
                instance: self.instance.clone(),
                server_pid: std::process::id(),
            },
        )?;
        let mut attachment = None;
        loop {
            let request = wire::read(pipe)?;
            if matches!(request, Request::StartWindow)
                && let Some(attachment) = &attachment
            {
                wire::write(pipe, &Reply::Ok)?;
                return self.serve_window(pipe, attachment);
            }
            let reply = self
                .request(&mut attachment, request)
                .unwrap_or_else(|error| Reply::Error(format!("{error:#}")));
            wire::write(pipe, &reply)?;
        }
    }

    fn request(&self, attachment: &mut Option<Attachment>, request: Request) -> Result<Reply> {
        match request {
            Request::Hello { .. } => bail!("session handshake already completed"),
            Request::StartWindow => bail!("attach to a session before starting a window"),
            Request::WindowFocus { .. } => bail!("start a session window before sending focus"),
            Request::List => {
                let names = self
                    .sessions
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, slot)| matches!(slot, Slot::Running(_)))
                    .map(|(name, _)| name.to_string())
                    .collect();
                Ok(Reply::Sessions(names))
            }
            Request::Create { name, launch } => {
                *attachment = Some(self.create(name, launch)?);
                Ok(Reply::Ok)
            }
            Request::Attach { name } => {
                *attachment = Some(self.attach(self.get(&name)?)?);
                Ok(Reply::Ok)
            }
            Request::Close { name } => {
                let session = self.get(&name)?;
                session.close();
                self.remove(session.key());
                Ok(Reply::Ok)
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
            Request::Command { layout, command } => {
                let attachment = attachment
                    .as_ref()
                    .context("attach to a session before sending commands")?;
                self.command(attachment, layout, command)
            }
        }
    }

    fn command(
        &self,
        attachment: &Attachment,
        layout: Option<u64>,
        command: Command,
    ) -> Result<Reply> {
        let (reply, ended) = attachment.session.command(attachment.id, layout, command)?;
        if ended {
            self.remove(attachment.session.key());
        }
        Ok(reply)
    }

    fn get(&self, name: &str) -> Result<Arc<Session>> {
        match self.sessions.lock().unwrap().get(name) {
            Some(Slot::Running(session)) => Ok(session.clone()),
            Some(Slot::Starting(_)) => bail!("session {name:?} is still starting"),
            None => bail!("session {name:?} is unavailable"),
        }
    }

    fn reserve(&self, name: String) -> Result<SessionKey> {
        ensure!(
            !name.trim().is_empty() && !name.chars().any(char::is_control),
            "invalid session name"
        );
        let name: Arc<str> = name.into();
        let mut sessions = self.sessions.lock().unwrap();
        match sessions.entry(name.clone()) {
            Entry::Vacant(entry) => {
                let id = next_id(&self.next_session)?;
                entry.insert(Slot::Starting(id));
                Ok(SessionKey { name, id })
            }
            Entry::Occupied(_) => bail!("session {name:?} already exists"),
        }
    }

    fn create(&self, name: String, launch: Launch) -> Result<Attachment> {
        let key = self.reserve(name)?;
        let wake = Wake::new(key.clone(), self.output.clone());
        let opened = (|| {
            let session = Arc::new(Session::open(wake.clone(), launch)?);
            let attachment = self.attach(session.clone())?;
            self.sessions
                .lock()
                .unwrap()
                .insert(key.name.clone(), Slot::Running(session));
            // A fast child can notify before its mux has been registered.
            wake.ready();
            Ok(attachment)
        })();
        if opened.is_err() {
            self.remove(&key);
        }
        opened
    }

    fn attach(&self, session: Arc<Session>) -> Result<Attachment> {
        let id = next_id(&self.next_attachment)?;
        session.attach(id)?;
        Ok(Attachment { id, session })
    }

    fn remove(&self, key: &SessionKey) {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions
            .get(&key.name)
            .is_some_and(|slot| slot.id() == key.id)
        {
            sessions.remove(&key.name);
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
