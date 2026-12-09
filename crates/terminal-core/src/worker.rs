use crate::{Frame, FrameHistory, Modes, Screen, Shared, TerminalEvent};
use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, after, never, select_biased, unbounded};
use std::{
    ops::RangeInclusive,
    sync::{Arc, Mutex, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

type Command = Box<dyn FnOnce(&mut Owner) + Send>;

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
            modes: screen.ghostty.modes(),
            scroll_limit: screen.ghostty.max_scroll_offset(),
            program_status: screen.program_status.summary(),
            hover,
        }
    }
}

pub(super) struct Worker(Sender<Command>);

impl Worker {
    pub fn query<T: Send + 'static>(&self, f: impl FnOnce(&mut Screen) -> T + Send + 'static) -> T {
        self.call(move |owner| f(&mut owner.screen))
    }

    /// Publish changes before the caller acts on the reply.
    pub fn update<T: Send + 'static>(
        &self,
        notify: bool,
        f: impl FnOnce(&mut Screen) -> (T, bool) + Send + 'static,
    ) -> T {
        self.call(move |owner| {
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
        let mut pointer = shared.pointer.lock().unwrap();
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
        let (send, reply) = mpsc::sync_channel(1);
        self.0
            .send(Box::new(move |owner| {
                let _ = send.send(f(&mut owner.screen));
            }))
            .map_err(|_| anyhow::anyhow!("terminal worker stopped"))?;
        reply
            .recv()
            .context("terminal worker dropped drag and drop reply")
    }

    fn call<T: Send + 'static>(&self, f: impl FnOnce(&mut Owner) -> T + Send + 'static) -> T {
        let (send, reply) = mpsc::sync_channel(1);
        self.0
            .send(Box::new(move |owner| {
                let _ = send.send(f(owner));
            }))
            .expect("terminal worker stopped");
        reply.recv().expect("terminal worker dropped reply")
    }
}

pub(super) fn start(
    create: impl FnOnce() -> Result<Screen> + Send + 'static,
    notify: Box<dyn Fn(TerminalEvent) + Send + Sync>,
    output: Receiver<Vec<u8>>,
    replies: mpsc::Sender<Vec<u8>>,
) -> Result<(Worker, Arc<Shared>)> {
    let (send, commands) = unbounded::<Command>();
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
    next_image: Option<Instant>,
    next_repaint: Instant,
    dirty: bool,
}

impl Owner {
    fn publish(&mut self, notify: bool) {
        self.next_repaint = Instant::now() + self.interval();
        let pointer = *self.shared.pointer.lock().unwrap();
        let display = Display::capture(&mut self.screen, pointer);
        self.next_image = display.frame.next_image_frame;
        // The consumer takes an Arc and releases this lock before copying or drawing.
        let previous = {
            let mut latest = self.shared.display.lock().unwrap();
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

    fn flush_effects(&mut self, controls: &mut crate::control_strings::ControlStrings) {
        for bytes in self.screen.take_replies() {
            let _ = self.replies.send(bytes);
        }
        if let Some(text) = self.screen.clipboard_write.take() {
            (self.shared.notify)(TerminalEvent::ClipboardWrite(text));
        }
        for (name, value) in controls.drain_user_var_events() {
            (self.shared.notify)(TerminalEvent::UserVarSet { name, value });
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
            let deadline = [
                self.dirty.then_some(self.next_repaint),
                self.screen.ghostty.hold_deadline(),
                self.next_image,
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
                        self.flush_effects(&mut controls);
                    }
                    Err(_) => {
                        self.screen.ghostty.release_render_hold();
                        self.flush_effects(&mut controls);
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
            // Avoid building another full frame for every PTY chunk during
            // a key burst while the host already has a redraw queued.
            let interactive =
                now < interactive_until && !self.shared.pending.load(Ordering::Acquire);
            if self.next_image.is_some_and(|at| at <= now)
                || (self.dirty && (now >= self.next_repaint || interactive))
            {
                self.publish(true);
            }
        }
    }
}
