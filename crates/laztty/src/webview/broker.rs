//! One sandbox bootstrap per attachment, shared by its pages. No filesystem
//! verification, process launch, pipe I/O or waits on the window thread.
use super::{profile::Profile, trust};
use anyhow::{Context, Result, bail};
use laztty_webview_protocol::{Command, Reply, read_reply, send};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{
    collections::{HashMap, VecDeque},
    process::{Command as Process, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

type Request = (u64, Command, Vec<u8>);
type Frame = (Reply, Vec<u8>);
thread_local! {
    static JOBS: std::cell::RefCell<Vec<thread::JoinHandle<()>>> = const { std::cell::RefCell::new(Vec::new()) };
}
pub(crate) fn finish_shutdown() {
    for job in JOBS.take() {
        let _ = job.join();
    }
}
#[derive(Default)]
struct Pending(VecDeque<Request>);
impl Pending {
    fn push(&mut self, request: Request) -> Result<()> {
        use laztty_webview_protocol::{Input, input::Pointer};
        let id = request.0;
        let motion = |cmd: &Command| {
            matches!(
                cmd,
                Command::Input(Input::Pointer {
                    event: Pointer::Move,
                    ..
                })
            )
        };
        if matches!(request.1, Command::Close) {
            let unsent = self
                .0
                .iter()
                .any(|r| r.0 == id && matches!(r.1, Command::Open { .. }));
            self.0.retain(|r| r.0 != id);
            if unsent {
                return Ok(());
            }
        } else if let Some(last) = self.0.back_mut()
            && last.0 == id
            && ((motion(&last.1) && motion(&request.1))
                || matches!(
                    (&last.1, &request.1),
                    (Command::Resize(_), Command::Resize(_))
                ))
        {
            *last = request;
            return Ok(());
        } else if self.0.len() >= 128 {
            if motion(&request.1) {
                return Ok(());
            }
            bail!("browser input queue full");
        }
        self.0.push_back(request);
        Ok(())
    }
}
#[derive(Default)]
struct Inbox {
    // Replace unpresented frames rather than queueing unbounded paint events.
    pages: HashMap<u64, Option<Frame>>,
    error: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Broker {
    tx: Arc<SyncSender<()>>,
    pending: Arc<Mutex<Pending>>,
    inbox: Arc<Mutex<Inbox>>,
}
impl Broker {
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let tx = Arc::new(tx);
        let alive = Arc::downgrade(&tx);
        let pending = Arc::<Mutex<Pending>>::default();
        let broker = Self {
            tx,
            pending: pending.clone(),
            inbox: Arc::default(),
        };
        let inbox = broker.inbox.clone();
        let job = thread::spawn(move || {
            let message = match run(rx, pending, alive, &inbox, &wake) {
                Ok(()) => "browser exited".to_owned(),
                Err(error) => format!("{error:#}"),
            };
            inbox.lock().unwrap().error = Some(message);
            wake();
        });
        JOBS.with_borrow_mut(|jobs| {
            jobs.retain(|job| !job.is_finished());
            jobs.push(job);
        });
        broker
    }
    pub(crate) fn exited(&self) -> bool {
        self.inbox.lock().unwrap().error.is_some()
    }
    pub(super) fn send(&self, id: u64, command: Command, body: Vec<u8>) -> Result<()> {
        // Register before queueing so no reply can arrive for an unknown page.
        let open = matches!(command, Command::Open { .. });
        if open {
            self.inbox.lock().unwrap().pages.insert(id, None);
        }
        if let Err(error) = self.pending.lock().unwrap().push((id, command, body)) {
            if open {
                self.inbox.lock().unwrap().pages.remove(&id);
            }
            return Err(error);
        }
        match self.tx.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
            Err(TrySendError::Disconnected(())) => bail!("CEF host disconnected"),
        }
    }
    pub(super) fn take(&self, id: u64) -> Result<Option<Frame>> {
        let mut inbox = self.inbox.lock().unwrap();
        if let Some(message) = &inbox.error {
            bail!("{message}")
        }
        Ok(inbox.pages.get_mut(&id).and_then(Option::take))
    }
    pub(super) fn forget(&self, id: u64, opened: bool) {
        self.inbox.lock().unwrap().pages.remove(&id);
        if opened {
            let _ = self.send(id, Command::Close, vec![]);
        }
    }
}

// The job handle lives in the GUI only. A crash must also terminate Chromium
// descendants even when a renderer is blocking the normal close path.
fn browser_job(child: &std::process::Child) -> std::io::Result<OwnedHandle> {
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: no name or inheritable security attributes, fresh owned handle.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW returned a non-null handle with sole ownership.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: both handles are alive, with the matching information class and size.
    unsafe {
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(job)
}

fn run(
    rx: Receiver<()>,
    pending: Arc<Mutex<Pending>>,
    alive: std::sync::Weak<SyncSender<()>>,
    inbox: &Mutex<Inbox>,
    wake: &impl Fn(),
) -> Result<()> {
    let exe = trust::executable()?;
    if alive.strong_count() == 0 {
        return Ok(());
    }
    let profile = Profile::create()?;
    let child = Process::new(&exe)
        .current_dir(exe.parent().context("browser directory")?)
        .env_clear()
        .envs(
            [
                "SystemRoot",
                "WINDIR",
                "USERPROFILE",
                "LOCALAPPDATA",
                "APPDATA",
                "TEMP",
                "TMP",
                "ProgramData",
                "ProgramFiles",
                "ProgramFiles(x86)",
            ]
            .into_iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
        )
        .env("LAZTTY_CEF_PROFILE", &profile.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            profile.cleanup();
            return Err(error).context("start sandboxed CEF host");
        }
    };
    let job = match browser_job(&child).and_then(|job| {
        profile.record(child.id())?;
        Ok(job)
    }) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            profile.cleanup();
            return Err(error.into());
        }
    };
    let mut input = child.stdin.take().context("browser input")?;
    let mut output = child.stdout.take().context("browser output")?;
    thread::spawn(move || {
        for () in rx {
            loop {
                let next = pending.lock().unwrap().0.pop_front();
                let Some((id, cmd, bytes)) = next else { break };
                if send(&mut input, id, &cmd, &bytes).is_err() {
                    return;
                }
            }
        }
    });
    // Keep the child reaper independent of both blocking pipe ends.
    let reaper = thread::spawn(move || {
        let mut deadline = None;
        while let Ok(None) = child.try_wait() {
            if deadline.is_none() && alive.strong_count() == 0 {
                deadline = Some(Instant::now() + Duration::from_secs(5));
            }
            if let Some(limit) = deadline
                && Instant::now() >= limit
            {
                let _ = child.kill();
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.wait();
        drop(job);
        profile.cleanup();
    });
    let error = loop {
        let (id, reply, body) = match read_reply(&mut output) {
            Ok(frame) => frame,
            Err(error) => break error,
        };
        let notify = {
            let mut inbox = inbox.lock().unwrap();
            let Some(slot) = inbox.pages.get_mut(&id) else {
                continue;
            };
            slot.replace((reply, body)).is_none()
        };
        if notify {
            wake();
        }
    };
    drop(output);
    inbox.lock().unwrap().error = Some(format!("read CEF frame: {error}"));
    wake();
    let _ = reaper.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_webview_protocol::Size;
    #[test]
    fn pending_resize_preserves_order_and_close_cancels_unsent_open() -> Result<()> {
        let mut queue = Pending::default();
        let size = Size {
            width: 8,
            height: 8,
        };
        queue.push((
            1,
            Command::Open {
                size,
                svg: false,
                shared: true,
            },
            vec![1],
        ))?;
        for width in 1..=256 {
            queue.push((1, Command::Resize(Size { width, ..size }), vec![]))?;
        }
        assert_eq!(queue.0.len(), 2);
        assert!(matches!(
            queue.0[1].1,
            Command::Resize(Size { width: 256, .. })
        ));
        queue.push((2, Command::Focus(true), vec![]))?;
        queue.push((1, Command::Close, vec![]))?;
        assert_eq!(queue.0.len(), 1);
        assert_eq!(queue.0[0].0, 2);
        for _ in 1..128 {
            queue.push((2, Command::Focus(false), vec![]))?;
        }
        queue.push((2, Command::Close, vec![]))?;
        assert_eq!(queue.0.len(), 1);
        assert!(matches!(queue.0[0].1, Command::Close));
        Ok(())
    }

    #[test]
    fn rejected_open_leaves_no_page_registered() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let broker = Broker {
            tx: Arc::new(tx),
            pending: Arc::default(),
            inbox: Arc::default(),
        };
        for id in 0..128 {
            broker
                .pending
                .lock()
                .unwrap()
                .push((id + 10, Command::Focus(true), vec![]))
                .unwrap();
        }
        let size = Size {
            width: 8,
            height: 8,
        };
        let open = Command::Open {
            size,
            svg: false,
            shared: true,
        };
        assert!(broker.send(1, open, vec![]).is_err());
        assert!(!broker.inbox.lock().unwrap().pages.contains_key(&1));
        // A page that was queued stays registered for its replies.
        broker.pending.lock().unwrap().0.clear();
        let open = Command::Open {
            size,
            svg: false,
            shared: true,
        };
        broker.send(2, open, vec![]).unwrap();
        assert!(broker.inbox.lock().unwrap().pages.contains_key(&2));
    }
}
