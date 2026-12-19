use crate::{FrameMode, Screen, Shared, TerminalEvent};
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, after, never, select_biased, unbounded};
use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
        atomic::Ordering, mpsc,
    },
    thread,
    time::{Duration, Instant},
};

mod display;
pub(super) use display::{Display, DisplayFrame, PublishedDisplay};

/// Acquire a mutex even if another thread panicked while holding it.
/// Used for mutexes protecting single-value swaps, caches, or simple
/// state containers whose inner values remain structurally valid.
pub fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Acquire a shared read lock even if another thread panicked while holding it.
pub fn read_or_recover<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Acquire an exclusive write lock even if another thread panicked while holding it.
pub fn write_or_recover<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

type Command = Box<dyn FnOnce(&mut Owner) + Send>;

/// An owned OSC 52 clipboard query from one pane. Answering never waits for
/// the terminal worker. Dropping the request releases it without a reply, and
/// a closed pane or a newer query from the pane makes it inert.
pub struct ClipboardReadRequest {
    id: u64,
    worker: Weak<Sender<Command>>,
    observer: Option<mpsc::Sender<(u64, Option<String>)>>,
}

impl ClipboardReadRequest {
    /// A request without a pane. It reports its answer, or `None` when it is
    /// released, to `observer`. For host routing tests.
    #[doc(hidden)]
    pub fn observed(id: u64, observer: mpsc::Sender<(u64, Option<String>)>) -> Self {
        Self {
            id,
            worker: Weak::new(),
            observer: Some(observer),
        }
    }

    /// Reply with UTF-8 text from the standard clipboard.
    pub fn answer(mut self, text: String) {
        self.finish(Some(text));
    }

    fn finish(&mut self, text: Option<String>) {
        let id = self.id;
        if let Some(observer) = self.observer.take() {
            let _ = observer.send((id, text.clone()));
        }
        if let Some(worker) = std::mem::take(&mut self.worker).upgrade() {
            let _ = worker.send(Box::new(move |owner: &mut Owner| {
                if let Some(reply) = owner.screen.clipboard_reads.answer(id, text.as_deref()) {
                    let _ = owner.replies.send(reply);
                }
            }));
        }
    }
}

impl Drop for ClipboardReadRequest {
    fn drop(&mut self) {
        self.finish(None);
    }
}

/// The only strong sender. Read requests hold weak senders, so they never keep
/// a closed pane's worker and Ghostty terminal alive.
pub(super) struct Worker {
    commands: Arc<Sender<Command>>,
    thread_id: thread::ThreadId,
}

impl Worker {
    pub fn query<T: Default + Send + 'static>(
        &self,
        f: impl FnOnce(&mut Screen) -> T + Send + 'static,
    ) -> T {
        self.try_query(f).unwrap_or_default()
    }

    /// Publish changes before the caller acts on the reply.
    pub fn update<T: Default + Send + 'static>(
        &self,
        notify: bool,
        f: impl FnOnce(&mut Screen) -> (T, bool) + Send + 'static,
    ) -> T {
        self.try_update(notify, f).unwrap_or_default()
    }

    pub fn try_update<T: Send + 'static>(
        &self,
        notify: bool,
        f: impl FnOnce(&mut Screen) -> (T, bool) + Send + 'static,
    ) -> Result<T> {
        self.try_call(move |owner| {
            let (result, changed) = f(&mut owner.screen);
            if changed {
                owner.publish(notify);
            }
            result
        })
    }

    #[cfg(test)]
    pub fn schedule_update(&self, f: impl FnOnce(&mut Screen) -> bool + Send + 'static) {
        let _ = self.commands.send(Box::new(move |owner| {
            if f(&mut owner.screen) {
                owner.publish(true);
            }
        }));
    }
    /// Native transfers can outlive the pane that started them.
    pub fn try_query<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Screen) -> T + Send + 'static,
    ) -> Result<T> {
        self.try_call(move |owner| f(&mut owner.screen))
    }

    fn try_call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Owner) -> T + Send + 'static,
    ) -> Result<T> {
        // A notification callback can call a public session method from this thread.
        ensure!(
            thread::current().id() != self.thread_id,
            "reentrant terminal worker call"
        );
        let (send, reply) = mpsc::sync_channel(1);
        self.commands
            .send(Box::new(move |owner| {
                let _ = send.send(f(owner));
            }))
            .map_err(|_| anyhow::anyhow!("terminal worker stopped"))?;
        reply.recv().context("terminal worker dropped reply")
    }
}

pub(super) fn start(
    create: impl FnOnce() -> Result<Screen> + Send + 'static,
    notify: Box<dyn Fn(TerminalEvent) + Send + Sync>,
    output: Receiver<Vec<u8>>,
    replies: mpsc::Sender<Vec<u8>>,
    frame_mode: FrameMode,
) -> Result<(Worker, Arc<Shared>)> {
    let (send, commands) = unbounded::<Command>();
    let send = Arc::new(send);
    let requests = Arc::downgrade(&send);
    let (ready, initialized) = mpsc::sync_channel(1);
    let thread = thread::Builder::new()
        .name("laztty-vt".into())
        .spawn(move || {
            let mut screen = match create() {
                Ok(screen) => screen,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            let cached = Arc::new(DisplayFrame::capture(&mut screen));
            let next_image = cached.frame.next_image_frame;
            let status = Arc::new(Display::capture(&screen, Some(&cached.frame)));
            let shared = Arc::new(Shared {
                display: Mutex::new(PublishedDisplay { status, cached }),
                frame_mode,
                notify,
                pending: Default::default(),
                output_interval_ns: Default::default(),
                input_revision: Default::default(),
                ended: Default::default(),
            });
            if ready.send(Ok(shared.clone())).is_ok() {
                Owner {
                    screen,
                    shared,
                    replies,
                    requests,
                    next_image,
                    next_repaint: Instant::now(),
                    dirty: false,
                }
                .run(output, commands);
            }
        })?;
    let shared = initialized.recv().context("initialize terminal worker")??;
    Ok((
        Worker {
            commands: send,
            thread_id: thread.thread().id(),
        },
        shared,
    ))
}

struct Owner {
    screen: Screen,
    shared: Arc<Shared>,
    replies: mpsc::Sender<Vec<u8>>,
    requests: Weak<Sender<Command>>,
    next_image: Option<Instant>,
    next_repaint: Instant,
    dirty: bool,
}

impl Owner {
    fn publish(&mut self, notify: bool) {
        self.publish_with(self.shared.frame_mode, notify);
    }

    fn publish_with(&mut self, frame_mode: FrameMode, notify: bool) {
        self.next_repaint = Instant::now() + self.interval();
        let frame = (frame_mode == FrameMode::Cache)
            .then(|| Arc::new(DisplayFrame::capture(&mut self.screen)));
        self.next_image = if let Some(frame) = &frame {
            frame.frame.next_image_frame
        } else {
            let next = self.screen.ghostty.tick_image_animation(Instant::now());
            self.screen.ghostty.native().trim_stale_render_images();
            next
        };
        let display = Arc::new(Display::capture(
            &self.screen,
            frame.as_ref().map(|frame| &frame.frame),
        ));
        let previous = {
            let mut latest = lock_or_recover(&self.shared.display);
            let status = std::mem::replace(&mut latest.status, display);
            let cached = frame.map(|frame| std::mem::replace(&mut latest.cached, frame));
            (status, cached)
        };
        drop(previous);
        self.dirty = false;
        if notify {
            self.shared.dirty();
        }
    }

    fn interval(&self) -> Duration {
        Duration::from_nanos(u64::from(
            self.shared.output_interval_ns.load(Ordering::Relaxed),
        ))
    }

    fn flush_effects(&mut self) {
        for bytes in self.screen.take_replies() {
            let _ = self.replies.send(bytes);
        }
        if let Some(text) = self.screen.clipboard_write.take() {
            (self.shared.notify)(TerminalEvent::ClipboardWrite(text));
        }
        if let Some(id) = self.screen.clipboard_reads.take_new() {
            (self.shared.notify)(TerminalEvent::ClipboardRead(ClipboardReadRequest {
                id,
                worker: self.requests.clone(),
                observer: None,
            }));
        }
        for event in self.screen.shell_events.drain(..) {
            (self.shared.notify)(TerminalEvent::Shell(event));
        }
        for body in self.screen.program_resume_reports.drain(..) {
            (self.shared.notify)(TerminalEvent::ProgramResume(body));
        }
        for (owner, event) in self.screen.kitty_drop.take_events() {
            (self.shared.notify)(TerminalEvent::KittyDnd { owner, event });
        }
    }

    fn run(mut self, mut output: Receiver<Vec<u8>>, commands: Receiver<Command>) {
        let mut controls = crate::control_strings::ControlStrings::default();
        let mut input_revision = 0;
        let mut interactive_until = Instant::now();
        loop {
            let cursors = &self.screen.multiple_cursors;
            let clear_held = cursors.clear_is_held();
            let deadline = [
                (self.dirty && !clear_held).then_some(self.next_repaint),
                self.screen.ghostty.hold_deadline(),
                self.screen.ghostty.apc_transfer_deadline(),
                cursors.clear_wakeup(),
                self.next_image.filter(|_| !clear_held),
            ]
            .into_iter()
            .flatten()
            .min();
            let timer = deadline.map_or_else(never, |at| {
                after(at.saturating_duration_since(Instant::now()))
            });
            select_biased! {
                // Input and viewport work can run before queued output. Repaint
                // timers likewise run even if the PTY keeps the queue full.
                recv(commands) -> command => {
                    let Ok(command) = command else { return };
                    command(&mut self);
                }
                recv(timer) -> _ => (),
                recv(output) -> data => match data {
                    Ok(bytes) => {
                        self.dirty |= controls.advance(&mut self.screen, &bytes);
                        self.screen.normalize_scroll_fraction();
                        self.screen.revision = self.screen.revision.wrapping_add(1);
                        self.flush_effects();
                    }
                    Err(_) => {
                        self.screen.clipboard_reads.reset();
                        self.screen.ghostty.disable_apc_v2();
                        self.screen.ghostty.release_render_hold();
                        self.screen.multiple_cursors.commit_pending_clear();
                        self.flush_effects();
                        self.screen.program_status.expire_transient();
                        self.screen.update_progress(None);
                        // Keep a last complete frame even if the worker is later unavailable.
                        self.publish_with(FrameMode::Cache, false);
                        self.shared.ended.store(true, Ordering::Release);
                        (self.shared.notify)(TerminalEvent::Output);
                        // The host may still inspect the final screen after EOF.
                        output = never();
                    }
                }
            }
            let now = Instant::now();
            self.screen.ghostty.expire_apc_transfer(now);
            let recent_input = self.shared.input_revision.load(Ordering::Acquire);
            if recent_input != input_revision {
                input_revision = recent_input;
                interactive_until = now + self.interval();
            }
            if self
                .screen
                .ghostty
                .hold_deadline()
                .is_some_and(|at| at <= now)
            {
                self.dirty |= self.screen.ghostty.release_render_hold();
            }
            self.dirty |= self.screen.multiple_cursors.expire_pending_clear(now);
            let clear_held = self.screen.multiple_cursors.clear_is_held();
            // Avoid requesting another publication for every PTY chunk during
            // a key burst while the host already has a redraw queued.
            let interactive =
                now < interactive_until && !self.shared.pending.load(Ordering::Acquire);
            if !clear_held
                && (self.next_image.is_some_and(|at| at <= now)
                    || (self.dirty && (now >= self.next_repaint || interactive)))
            {
                self.publish(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    fn poison_mutex<T: Send + 'static>(
        mutex: Arc<Mutex<T>>,
        modify: impl FnOnce(&mut T) + Send + 'static,
    ) {
        let handle = thread::spawn(move || {
            let mut guard = mutex.lock().unwrap();
            modify(&mut guard);
            panic!("intentional poison for test");
        });
        assert!(handle.join().is_err());
    }

    #[test]
    fn lock_or_recover_returns_inner_value_from_poisoned_mutex() {
        let mutex = Arc::new(Mutex::new(10u32));
        poison_mutex(mutex.clone(), |value| *value = 42);
        assert!(mutex.is_poisoned());
        assert_eq!(*lock_or_recover(&mutex), 42);
    }

    #[test]
    fn rwlock_recover_returns_inner_value_from_poisoned_rwlock() {
        let lock = Arc::new(RwLock::new(10u32));
        let writer = lock.clone();
        let handle = thread::spawn(move || {
            let mut guard = writer.write().unwrap();
            *guard = 42;
            panic!("intentional rwlock poison for test");
        });
        assert!(handle.join().is_err());
        assert!(lock.is_poisoned());
        assert_eq!(*read_or_recover(&lock), 42);
        *write_or_recover(&lock) = 99;
        assert_eq!(*read_or_recover(&lock), 99);
    }

    #[test]
    fn stopped_worker_returns_errors_and_defaults_without_panicking() {
        let (send, recv) = unbounded::<Command>();
        drop(recv);
        let stopped = thread::spawn(|| ());
        let worker = Worker {
            commands: Arc::new(send),
            thread_id: stopped.thread().id(),
        };
        stopped.join().unwrap();

        let query_err = worker.try_query(|screen| screen.revision).unwrap_err();
        assert!(query_err.to_string().contains("terminal worker stopped"));

        let update_err = worker
            .try_update(false, |screen| (screen.revision, false))
            .unwrap_err();
        assert!(update_err.to_string().contains("terminal worker stopped"));

        assert_eq!(worker.query(|_| 7u32), 0);
        assert!(!worker.update(false, |_| (true, true)));
    }

    #[test]
    fn dropped_reply_returns_error_and_default_without_panicking() {
        let (send, recv) = unbounded::<Command>();
        let dropper = thread::spawn(move || {
            for command in recv {
                drop(command);
            }
        });
        let worker = Worker {
            commands: Arc::new(send),
            thread_id: dropper.thread().id(),
        };

        let query_err = worker.try_query(|screen| screen.revision).unwrap_err();
        assert!(
            query_err
                .to_string()
                .contains("terminal worker dropped reply")
        );
        assert_eq!(worker.query(|_| 9u32), 0);
        assert!(!worker.update(false, |_| (true, true)));

        drop(worker);
        dropper.join().unwrap();
    }

    #[test]
    fn idle_worker_expires_orzma_and_eof_retires_a_pending_upload() {
        let (out_tx, out_rx) = unbounded::<Vec<u8>>();
        let (reply_tx, reply_rx) = mpsc::channel::<Vec<u8>>();
        let (notify_tx, notify_rx) = mpsc::channel();
        let (worker, shared) = start(
            || {
                let mut screen = Screen::new(Size::new(20, 4)?)?;
                assert!(screen.ghostty.enable_apc_v2());
                Ok(screen)
            },
            Box::new(move |_| {
                let _ = notify_tx.send(());
            }),
            out_rx,
            reply_tx,
            FrameMode::OnDemand,
        )
        .unwrap();

        let deadline = worker
            .try_query(|screen| {
                // Shorten the wait via the clock input, not the ten-second deadline policy.
                let started = Instant::now() - Duration::from_millis(9_750);
                screen
                    .ghostty
                    .dispatch_v2_at(b"Oa=T,i=5,c=2,r=1,m=1;PGI+".to_vec(), started);
                screen.ghostty.apc_transfer_deadline().unwrap()
            })
            .unwrap();
        thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(350),
        );
        // This is the first command after the idle timer. It observes the state before
        // this command itself can trigger the post-select maintenance in the worker.
        assert_eq!(
            worker
                .try_query(|screen| screen.ghostty.apc_transfer_deadline())
                .unwrap(),
            None
        );

        out_tx
            .send(b"\x1b_Oa=T,i=5,c=2,r=1,m=1;PGI+\x1b\\\x1b_Oa=q,i=6,e=T\x1b\\".to_vec())
            .unwrap();
        assert_eq!(
            reply_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            b"\x1b_Oi=6,e=T;OK\x1b\\"
        );
        assert!(
            worker
                .try_query(|screen| screen.ghostty.apc_transfer_deadline())
                .unwrap()
                .is_some()
        );
        drop(out_tx);
        let limit = Instant::now() + Duration::from_secs(3);
        while !shared.ended.load(Ordering::Acquire) {
            notify_rx
                .recv_timeout(limit.saturating_duration_since(Instant::now()))
                .unwrap();
        }
        assert_eq!(
            worker
                .try_query(|screen| screen.ghostty.apc_transfer_deadline())
                .unwrap(),
            None
        );
        let ignored = worker
            .try_query(|screen| {
                screen
                    .ghostty
                    .write(b"\x1b_Om=0;eDwvYj4=\x1b\\\x1b_Oa=q,i=6,e=T\x1b\\");
                screen.take_replies().is_empty()
            })
            .unwrap();
        assert!(ignored);
    }

    #[test]
    fn publish_recovers_from_poisoned_display() {
        let (_out_tx, out_rx) = unbounded::<Vec<u8>>();
        let (reply_tx, _reply_rx) = mpsc::channel::<Vec<u8>>();
        let (worker, shared) = start(
            || Screen::new(Size::new(20, 4)?),
            Box::new(|_| {}),
            out_rx,
            reply_tx,
            FrameMode::Cache,
        )
        .unwrap();

        let shared_for_display = shared.clone();
        let _ = thread::spawn(move || {
            let _guard = shared_for_display.display.lock().unwrap();
            panic!("poison display");
        })
        .join();
        assert!(shared.display.is_poisoned());

        let revision = worker
            .try_update(false, |screen| {
                screen.revision = screen.revision.wrapping_add(1);
                (screen.revision, true)
            })
            .unwrap();
        assert_eq!(lock_or_recover(&shared.display).status.revision, revision);
    }
}
