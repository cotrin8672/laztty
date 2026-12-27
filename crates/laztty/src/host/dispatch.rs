mod startup;

use super::{
    dropped_files, taskbar,
    win32::{NON_RUDE_WINDOW, mark_windowed, window_proc},
};
use crate::session_window::AttachedWindow;
use crate::{
    gui::{EventDispatcher, Wake, WindowEvent, create_gui_window, hwnd, run_event_loop},
    options::Options,
    session_client::SessionClient,
};
use anyhow::{Result, ensure};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ptr::{from_ref, null_mut},
    rc::Rc,
    sync::Arc,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{LPARAM, POINT, WPARAM},
    UI::{
        Shell::{RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            RemovePropW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
            SetWindowPos,
        },
    },
};
use winit::{
    dpi::PhysicalSize,
    event::WindowEvent as WinitEvent,
    event_loop::{ActiveEventLoop, EventLoopProxy},
    window::Window,
};

#[cfg(test)]
pub fn run(options: Options, client: SessionClient) -> Result<()> {
    run_with_connection(options, || Ok(client))
}

pub(crate) fn run_connecting(
    options: Options,
    connect: impl FnOnce() -> Result<SessionClient> + Send,
) -> Result<()> {
    startup::overlap(connect, |pending| {
        run_with_connection(options, || pending.finish())
    })
}

fn run_with_connection(
    options: Options,
    client: impl FnOnce() -> Result<SessionClient>,
) -> Result<()> {
    run_event_loop(|event_loop, proxy| WindowDispatch::create(event_loop, options, client, proxy))
}

pub(crate) struct WindowDispatch {
    pub(super) model: RefCell<AttachedWindow>,
    outcome: Cell<(bool, Option<Instant>)>,
    pending: RefCell<VecDeque<WindowEvent>>,
    error: RefCell<Option<anyhow::Error>>,
    pub(super) file_drop_target: RefCell<Option<dropped_files::Registration>>,
    /// A native drag from this window is in its modal loop.
    dragging: Cell<bool>,
    pub(super) button_points:
        RefCell<VecDeque<(winit::event::ElementState, winit::event::MouseButton, POINT)>>,
    pub(super) forwarding_mouse_up: Cell<bool>,
    ime_gate: crate::keyboard::LeaderImeGate,
    /// An IME association change to apply once the model is released.
    ime_allowed: Cell<Option<bool>>,
    pub(super) proxy: EventLoopProxy<Wake>,
    pub(super) taskbar: taskbar::TaskbarProgress,
    pub(super) window: Arc<Window>,
}

impl Drop for WindowDispatch {
    fn drop(&mut self) {
        drop(self.file_drop_target.get_mut().take());
        if let Ok(hwnd) = hwnd(&self.window) {
            super::notification::remove(hwnd);
            // SAFETY: `hwnd` is live; removing our property and subclass before `self` drops prevents dangling `reference`.
            unsafe {
                RemovePropW(hwnd, NON_RUDE_WINDOW);
                RemoveWindowSubclass(hwnd, Some(window_proc), 0);
            }
        }
        self.model.get_mut().close_dnd();
    }
}

impl EventDispatcher for WindowDispatch {
    fn dispatch(&self, event: WindowEvent) -> Result<(bool, Option<Instant>)> {
        WindowDispatch::dispatch(self, event)
    }
}

impl WindowDispatch {
    pub(crate) fn create(
        event_loop: &ActiveEventLoop,
        mut options: Options,
        client: impl FnOnce() -> Result<SessionClient>,
        proxy: EventLoopProxy<Wake>,
    ) -> Result<Rc<Self>> {
        let maximized = options.start_maximized;
        // HWND, DX12 and fonts can be prepared without waiting for the
        // server. Do not show or bind the window until the attach succeeds.
        let gui = create_gui_window(event_loop, &mut options);
        let client = client()?;
        let (renderer, window) = gui?;
        let window = Arc::new(window);
        let (w, h) = window.inner_size().into();
        let hwnd = hwnd(&window)?;
        let model = AttachedWindow::create(window.clone(), renderer, options, client, &proxy)?;
        let dispatch = Rc::new(WindowDispatch {
            model: RefCell::new(model),
            outcome: Cell::new((false, None)),
            pending: RefCell::default(),
            error: RefCell::default(),
            file_drop_target: RefCell::default(),
            dragging: Cell::new(false),
            button_points: RefCell::default(),
            forwarding_mouse_up: Cell::new(false),
            ime_gate: crate::keyboard::LeaderImeGate::default(),
            ime_allowed: Cell::new(None),
            proxy,
            taskbar: taskbar::TaskbarProgress::new(hwnd),
            window,
        });
        // SAFETY: `dispatch` is heap-allocated and kept alive until `RemoveWindowSubclass` runs on drop.
        unsafe {
            ensure!(
                SetWindowSubclass(hwnd, Some(window_proc), 0, from_ref(&*dispatch) as usize) != 0,
                "install terminal input and chrome hook: {}",
                std::io::Error::last_os_error()
            );
        }
        match dropped_files::Registration::register(hwnd, &dispatch) {
            Ok(registration) => *dispatch.file_drop_target.borrow_mut() = Some(registration),
            Err(error) => {
                tracing::warn!("file drops unavailable: OLE registration failed: {error}")
            }
        }
        dispatch.show(maximized, w, h)?;
        crate::session_cli::launch::notify(Ok(()));
        dispatch.drain();
        Ok(dispatch)
    }

    fn show(&self, start_maximized: bool, w: u32, h: u32) -> Result<()> {
        let hwnd = hwnd(&self.window)?;
        // SAFETY: `hwnd` is a live window handle owned by `self.window`.
        unsafe {
            if !self.window.is_decorated() {
                ensure!(
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED
                    ) != 0,
                    "apply native resize frame: {}",
                    std::io::Error::last_os_error()
                );
                // winit assumes undecorated windows have no nonclient margins.
                let outer = self.window.outer_size();
                let inner = self.window.inner_size();
                let _ = self.window.request_inner_size(PhysicalSize::new(
                    w + outer.width.saturating_sub(inner.width),
                    h + outer.height.saturating_sub(inner.height),
                ));
            }
        }
        mark_windowed(hwnd)?;
        self.window.set_maximized(start_maximized);
        self.window.set_visible(true);
        Ok(())
    }

    pub(crate) fn dispatch(&self, event: WindowEvent) -> Result<(bool, Option<Instant>)> {
        // Match native coordinates without changing winit's buffered event order.
        let positioned = match &event {
            WindowEvent::Winit(WinitEvent::MouseInput { state, button, .. }) => {
                let mut points = self.button_points.borrow_mut();
                let index = points
                    .iter()
                    .position(|(s, b, _)| s == state && b == button);
                index.and_then(|i| points.remove(i))
            }
            _ => None,
        };
        let event = positioned.map_or(event, |(state, button, point)| {
            WindowEvent::MouseButtonAt(state, button, point)
        });
        self.enqueue(event);
        self.error.take().map_or(Ok(self.outcome.get()), Err)
    }

    pub(super) fn deliver(&self, id: u32, wp: WPARAM, lp: LPARAM) {
        self.enqueue(WindowEvent::Message(id, wp, lp));
    }

    pub(super) fn enqueue(&self, event: WindowEvent) {
        self.pending.borrow_mut().push_back(event);
        self.drain();
    }

    pub(super) fn drain(&self) {
        // A native drag runs a modal loop that dispatches window events. Start
        // it only after releasing the model, so those events reach the window.
        while let Some((plan, hub)) = self.drain_model() {
            if self.dragging.replace(true) {
                break;
            }
            crate::dnd::outgoing::run(plan, &hub);
            self.dragging.set(false);
        }
        if let Some(allowed) = self.ime_allowed.take() {
            // Before the next message is dequeued, so the key after the leader
            // never reaches the IME. Outside the model borrow: changing the
            // association sends IME messages back to this window.
            self.window.set_ime_allowed(allowed);
        }
        if self.outcome.get().0 {
            let _ = self.proxy.send_event(Wake::Exit);
        }
    }

    fn sync_ime(&self, model: &AttachedWindow) {
        let now = Instant::now();
        if let Some(allowed) = self.ime_gate.sync(
            model.leader_deadline(),
            model.key_table_active(),
            model.webview_focused(),
            now,
        ) {
            self.ime_allowed.set(Some(allowed));
        }
    }

    fn drain_model(&self) -> Option<(crate::dnd::outgoing::DragPlan, Arc<crate::dnd::DndHub>)> {
        let Ok(mut model) = self.model.try_borrow_mut() else {
            return None;
        };
        while !self.outcome.get().0 {
            let Some(event) = self.pending.borrow_mut().pop_front() else {
                break;
            };
            if self.error.borrow().is_some() {
                break;
            }
            let button_created = matches!(event, WindowEvent::TaskbarButtonCreated);
            let refresh_progress = button_created
                || matches!(
                    event,
                    WindowEvent::Wake(Wake::Output)
                        | WindowEvent::Winit(WinitEvent::RedrawRequested)
                );
            match model.dispatch(event) {
                Ok(next) => {
                    self.outcome.set(next);
                    self.sync_ime(&model);
                    if next.0 {
                        model.close_dnd();
                    }
                    if refresh_progress && !next.0 {
                        let progress = model.progress();
                        self.taskbar.update(progress, button_created);
                    }
                }
                Err(error) => {
                    model.close_dnd();
                    self.fail(error);
                    break;
                }
            }
        }
        if self.outcome.get().0 || self.dragging.get() || self.error.borrow().is_some() {
            return None;
        }
        model.take_drag()
    }

    fn fail(&self, error: anyhow::Error) {
        self.error.replace(Some(error));
        let _ = self.proxy.send_event(Wake::Exit);
    }
}
