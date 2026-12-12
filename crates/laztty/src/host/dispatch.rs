use super::{
    Host, Wake, dropped_files, taskbar,
    win32::{NON_RUDE_WINDOW, mark_windowed, window_proc},
};
use crate::{
    gui::{create_gui_window, hwnd},
    options::Options,
};
use anyhow::{Result, ensure};
use laztty_core::TerminalSession;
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
        Shell::{DragAcceptFiles, RemoveWindowSubclass, SetWindowSubclass},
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

/// Windows may deliver another event synchronously inside a clipboard, IME
/// or sizing call. Queue owned scalar events while the host is borrowed.
pub(crate) enum WindowEvent {
    FlushKeyboard,
    CheckDeadlines,
    TaskbarButtonCreated,
    Message(u32, WPARAM, LPARAM),
    FilesDropped(POINT, Vec<std::path::PathBuf>),
    /// Pointer over the non-client area, in client coordinates.
    NonClientMove(POINT),
    NonClientLeave,
    /// A click released on the Maximize button reported as `HTMAXBUTTON`.
    MaximizeButton,
    Winit(WinitEvent),
    Wake(Wake),
}

pub(super) enum Model {
    Direct(Box<Host>),
    Attached(Box<crate::session_window::AttachedWindow>),
}

impl Model {
    fn close_dnd(&self) {
        match self {
            Self::Direct(host) => host.notifications.dnd.close(),
            Self::Attached(window) => window.close_dnd(),
        }
    }
}

pub(crate) struct WindowDispatch {
    pub(super) model: RefCell<Model>,
    outcome: Cell<(bool, Option<Instant>)>,
    pending: RefCell<VecDeque<WindowEvent>>,
    error: RefCell<Option<anyhow::Error>>,
    pub(super) file_drop_target: RefCell<Option<dropped_files::Registration>>,
    /// A native drag from this window is in its modal loop.
    dragging: Cell<bool>,
    ime_gate: Rc<crate::keyboard::LeaderImeGate>,
    pub(super) proxy: EventLoopProxy<Wake>,
    pub(super) taskbar: taskbar::TaskbarProgress,
    pub(super) window: Arc<Window>,
}

impl Drop for WindowDispatch {
    fn drop(&mut self) {
        drop(self.file_drop_target.get_mut().take());
        if let Ok(hwnd) = hwnd(&self.window) {
            // SAFETY: `hwnd` is live; removing our property and subclass before `self` drops prevents dangling `reference`.
            unsafe {
                RemovePropW(hwnd, NON_RUDE_WINDOW);
                RemoveWindowSubclass(hwnd, Some(window_proc), 0);
            }
        }
        if let Model::Direct(host) = self.model.get_mut() {
            host.dnd_hub().close();
            host.close_forms();
            drop(host.session_end.take());
            host.session.for_each(TerminalSession::shutdown);
        }
    }
}

impl WindowDispatch {
    pub(crate) fn create(
        event_loop: &ActiveEventLoop,
        mut options: Options,
        client: Option<crate::session_client::SessionClient>,
        proxy: EventLoopProxy<Wake>,
        ime_gate: Rc<crate::keyboard::LeaderImeGate>,
    ) -> Result<Rc<Self>> {
        let maximized = options.start_maximized;
        let (renderer, window) = create_gui_window(event_loop, &mut options)?;
        let window = Arc::new(window);
        let (w, h) = window.inner_size().into();
        let hwnd = hwnd(&window)?;
        ime_gate.bind(hwnd);
        let model = match client {
            Some(client) => {
                Model::Attached(Box::new(crate::session_window::AttachedWindow::create(
                    window.clone(),
                    renderer,
                    options,
                    client,
                    &proxy,
                    Rc::clone(&ime_gate),
                )?))
            }
            None => Model::Direct(Box::new(Host::open(
                window.clone(),
                renderer,
                options,
                proxy.clone(),
                Rc::clone(&ime_gate),
            )?)),
        };
        let dispatch = Rc::new(WindowDispatch {
            model: RefCell::new(model),
            outcome: Cell::new((false, None)),
            pending: RefCell::default(),
            error: RefCell::default(),
            file_drop_target: RefCell::default(),
            dragging: Cell::new(false),
            ime_gate,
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
                tracing::warn!("register OLE file drops: {error}");
                // SAFETY: `hwnd` is a live window handle owned by this host.
                unsafe { DragAcceptFiles(hwnd, 1) };
            }
        }
        dispatch.show(maximized, w, h)?;
        if let Model::Direct(host) = &mut *dispatch.model.borrow_mut() {
            host.update_socket_panes();
            host.configure_webview();
        }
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
        if self.outcome.get().0 {
            let _ = self.proxy.send_event(Wake::Exit);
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
            let outcome = match &mut *model {
                Model::Direct(host) => host
                    .event(event)
                    .map(|()| (host.exit, host.next_deadline())),
                Model::Attached(host) => host.dispatch(event),
            };
            match outcome {
                Ok(next) => {
                    self.outcome.set(next);
                    match &*model {
                        Model::Direct(host) => self.ime_gate.sync(
                            host.shortcuts.borrow().leader_deadline,
                            host.webview_focused(),
                        ),
                        Model::Attached(host) => self.ime_gate.sync(host.leader_deadline(), false),
                    }
                    if next.0 {
                        model.close_dnd();
                    }
                    if refresh_progress && !next.0 {
                        let progress = match &*model {
                            Model::Direct(host) => host.session.progress(),
                            Model::Attached(host) => host.progress(),
                        };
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
        match &mut *model {
            Model::Direct(host) => host
                .file_drag
                .take_drag()
                .map(|plan| (plan, host.dnd_hub())),
            Model::Attached(window) => window.take_drag(),
        }
    }

    fn fail(&self, error: anyhow::Error) {
        self.error.replace(Some(error));
        let _ = self.proxy.send_event(Wake::Exit);
    }
}
