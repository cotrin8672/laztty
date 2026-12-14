use crate::{Frame, FrameHistory, Modes, Screen, Shared, TerminalEvent};
use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, after, never, select_biased, unbounded};
use std::{
    ops::RangeInclusive,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
        atomic::Ordering, mpsc,
    },
    thread,
    time::{Duration, Instant},
};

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

/// A complete view produced on the same thread as the Ghostty terminal.
pub(super) struct Display {
    pub frame: Frame,
    pub history: FrameHistory,
    pub revision: u64,
    pub modes: Modes,
    pub scroll_limit: usize,
    pub program_status: Option<String>,
    pub hover: Option<((u16, i32), RangeInclusive<usize>)>,
}

impl Display {
    fn capture(screen: &mut Screen, pointer: Option<(u16, i32)>) -> Self {
        let frame = screen.frame_for_display(true);
        let hover = pointer.and_then(|(col, row)| {
            screen
                .link_cells(&frame, col, row)
                .map(|cells| ((col, row), cells))
        });
        Self {
            frame,
            history: screen.frame_history(),
            revision: screen.revision,
            modes: screen.ghostty.native().modes(),
            scroll_limit: screen.ghostty.max_scroll_offset(),
            program_status: screen.program_status.summary(),
            hover,
        }
    }
}

/// The only strong sender. Read requests hold weak senders, so they never keep
/// a closed pane's worker and Ghostty terminal alive.
pub(super) struct Worker(Arc<Sender<Command>>);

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

    pub fn schedule_update(&self, f: impl FnOnce(&mut Screen) -> bool + Send + 'static) {
        let _ = self.0.send(Box::new(move |owner| {
            if f(&mut owner.screen) {
                owner.publish(true);
            }
        }));
    }

    pub fn schedule_redraw(
        &self,
        f: impl FnOnce(&mut Screen) -> bool + Send + 'static,
    ) -> mpsc::Receiver<()> {
        let (done, receiver) = mpsc::channel();
        let _ = self.0.send(Box::new(move |owner| {
            if f(&mut owner.screen) {
                owner.publish(false);
            }
            let _ = done.send(());
            owner.shared.dirty();
        }));
        receiver
    }

    pub fn update_hover(&self, shared: &Shared, position: Option<(u16, i32)>) {
        let mut pointer = lock_or_recover(&shared.pointer);
        if *pointer != position {
            *pointer = position;
            drop(pointer);
            self.schedule_update(|_| true);
        }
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
        let (send, reply) = mpsc::sync_channel(1);
        self.0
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
) -> Result<(Worker, Arc<Shared>)> {
    let (send, commands) = unbounded::<Command>();
    let send = Arc::new(send);
    let requests = Arc::downgrade(&send);
    let (ready, initialized) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("laztty-vt".into())
        .spawn(move || {
            let mut screen = match create() {
                Ok(screen) => screen,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            let display = Display::capture(&mut screen, None);
            let next_image = display.frame.next_image_frame;
            let shared = Arc::new(Shared {
                display: Mutex::new(Arc::new(display)),
                pointer: Mutex::new(None),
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
    Ok((Worker(send), shared))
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
        self.next_repaint = Instant::now() + self.interval();
        let pointer = *lock_or_recover(&self.shared.pointer);
        let display = Display::capture(&mut self.screen, pointer);
        self.next_image = display.frame.next_image_frame;
        // The consumer takes an Arc and releases this lock before copying or drawing.
        let previous = {
            let mut latest = lock_or_recover(&self.shared.display);
            std::mem::replace(&mut *latest, Arc::new(display))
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
            let clear_deadline = self.screen.multiple_cursors.clear_deadline();
            let deadline = [
                (self.dirty && clear_deadline.is_none()).then_some(self.next_repaint),
                self.screen.ghostty.hold_deadline(),
                clear_deadline,
                self.next_image.filter(|_| clear_deadline.is_none()),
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
                        self.screen.ghostty.release_render_hold();
                        self.screen.multiple_cursors.commit_pending_clear();
                        self.flush_effects();
                        self.screen.program_status.expire_transient();
                        self.screen.update_progress(None);
                        self.publish(false);
                        self.shared.ended.store(true, Ordering::Release);
                        (self.shared.notify)(TerminalEvent::Output);
                        // The host may still inspect the final screen after EOF.
                        output = never();
                    }
                }
            }
            let now = Instant::now();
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
            if self
                .screen
                .multiple_cursors
                .clear_deadline()
                .is_some_and(|at| at <= now)
            {
                self.dirty |= self.screen.multiple_cursors.commit_pending_clear();
            }
            let clear_held = self.screen.multiple_cursors.clear_deadline().is_some();
            // Avoid building another full frame for every PTY chunk during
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
        let worker = Worker(Arc::new(send));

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
        let worker = Worker(Arc::new(send));

        let dropper = thread::spawn(move || {
            for command in recv {
                drop(command);
            }
        });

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
    fn hover_and_publish_recover_from_poisoned_shared_mutexes() {
        let (_out_tx, out_rx) = unbounded::<Vec<u8>>();
        let (reply_tx, _reply_rx) = mpsc::channel::<Vec<u8>>();
        let (worker, shared) = start(
            || Screen::new(Size::new(20, 4)?),
            Box::new(|_| {}),
            out_rx,
            reply_tx,
        )
        .unwrap();

        let shared_for_pointer = shared.clone();
        let _ = thread::spawn(move || {
            let mut guard = shared_for_pointer.pointer.lock().unwrap();
            *guard = Some((1, 2));
            panic!("poison pointer");
        })
        .join();
        assert!(shared.pointer.is_poisoned());

        let shared_for_display = shared.clone();
        let _ = thread::spawn(move || {
            let _guard = shared_for_display.display.lock().unwrap();
            panic!("poison display");
        })
        .join();
        assert!(shared.display.is_poisoned());

        worker.update_hover(&shared, Some((3, 1)));
        let revision = worker
            .try_update(false, |screen| {
                screen.revision = screen.revision.wrapping_add(1);
                (screen.revision, true)
            })
            .unwrap();
        assert_eq!(lock_or_recover(&shared.display).revision, revision);
        assert_eq!(*lock_or_recover(&shared.pointer), Some((3, 1)));
    }
}
