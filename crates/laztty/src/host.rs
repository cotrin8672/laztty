mod actions;
#[cfg(test)]
mod chrome_tests;
mod clipboard_read;
#[cfg(test)]
mod clipboard_test;
pub(crate) mod compose;
mod config;
mod copy_mode;
mod dispatch;
pub(crate) mod dividers;
pub(crate) mod dropped_files;
mod events;
mod forms;
pub(crate) mod keyboard;
mod modal_overlay;
pub(crate) mod motion;
mod panes;
pub(crate) mod pointer;
mod pointer_capture;
mod search;
mod shell_events;
mod socket_protocol;
mod socket_webview;
pub(crate) mod split_motion;
mod taskbar;
mod timers;
mod webview;
mod wheel;
mod win32;

pub(crate) use config::scaled_font_size;
pub(crate) use dispatch::{WindowDispatch, WindowEvent};
pub(crate) use win32::set_acrylic;
pub use win32::show_error;

#[cfg(test)]
use crate::clipboard::set as set_clipboard;
use crate::{
    clipboard::{ClipboardOwner, get as get_clipboard},
    config::Action,
    gui::{hwnd, window_dpi},
    keyboard::ShortcutState,
    options::{Background, Options},
    session_server::NAMED_PANE_ENV,
    session_wire::PaneEvent,
    watch::PathWatcher,
};
use actions::is_window_drag_chord;
use anyhow::{Context, Result};
use dispatch::Model;
use forms::{CliForm, PaneForms};
use laztty_core::{
    ClipboardBackend, Modifiers, TerminalEvent, TerminalHooks, TerminalSession, lock_or_recover,
};
use laztty_render::Renderer;
use laztty_session::{EndOutcome, FIRST_PANE_ID, Multiplexer, PaneId, PaneProgram};
use laztty_surface::PANE_IPC_ENV;
use shell_events::ShellNotifications;
use socket_webview::SocketWebViews;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
};
use webview::{PaneWebView, WebViewTarget};
#[cfg(test)]
use win32::wide;
use windows_sys::Win32::{Foundation::*, UI::Input::KeyboardAndMouse::*};
use winit::{event_loop::EventLoopProxy, window::Window};

#[derive(Clone, Copy)]
pub(crate) enum Wake {
    Output,
    ConfigChanged,
    WebAssetsChanged,
    WebView,
    FormRequest,
    Exit,
    PointerCancelled,
    ClosePane,
    CloseTab,
    KittyDnd,
}

pub(super) struct TerminalNotifications {
    proxy: EventLoopProxy<Wake>,
    queued: AtomicBool,
    clipboard_write: Mutex<Option<String>>,
    clipboard_read: clipboard_read::PendingRead,
    clipboard_owner: Option<Arc<ClipboardOwner>>,
    shell_notifications: ShellNotifications,
    dnd: Arc<crate::dnd::DndHub>,
}

impl TerminalNotifications {
    fn notify(&self, pane_id: PaneId, event: TerminalEvent) {
        match event {
            TerminalEvent::Output => (),
            TerminalEvent::KittyDnd { event, .. } => {
                // The hub wakes the window only for work on the UI thread.
                self.dnd.deliver(pane_id, event);
                return;
            }
            TerminalEvent::ClipboardWrite(text) => {
                *lock_or_recover(&self.clipboard_write) = Some(text)
            }
            TerminalEvent::ClipboardRead(request) => self.clipboard_read.replace(pane_id, request),
            TerminalEvent::Shell(event) => {
                if !self.shell_notifications.send(pane_id, event) {
                    return;
                }
            }
        }
        self.wake();
    }

    fn wake(&self) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            let _ = self.proxy.send_event(Wake::Output);
        }
    }

    fn apply_clipboard(&self, hwnd: HWND) {
        let text = lock_or_recover(&self.clipboard_write).take();
        if let Some(text) = text {
            crate::clipboard::write_from_terminal(self.clipboard_hwnd(hwnd), &text);
        }
    }

    fn clipboard_hwnd(&self, fallback: HWND) -> HWND {
        self.clipboard_owner
            .as_deref()
            .map_or(fallback, ClipboardOwner::hwnd)
    }
}

pub(super) struct Host {
    animations_enabled: bool,
    split_transition: Option<motion::SplitTransition>,
    presented_split: Option<split_motion::SplitFrame>,
    monitor: Option<winit::monitor::MonitorHandle>,
    refresh_rate: u32,
    shortcuts: Rc<RefCell<ShortcutState>>,
    chrome: crate::chrome::WindowChrome,
    file_drag: dropped_files::FileDrag,
    notifications: Arc<TerminalNotifications>,
    shell_event_error: Option<String>,
    clipboard_reads: crate::clipboard::ReadGate<(PaneId, laztty_core::ClipboardReadRequest)>,
    shell_events: Receiver<PaneEvent>,
    cursor_color: Option<laztty_core::Rgb>,
    output_proxy: EventLoopProxy<Wake>,
    hwnd: HWND,
    session: Multiplexer,
    session_end: Option<EndOutcome>,
    // The controller must close before the renderer and its composition target.
    webview: Option<PaneWebView>,
    cli_form: Option<CliForm>,
    socket_webviews: SocketWebViews,
    webview_order: Vec<WebViewTarget>,
    presented_webviews: Vec<(WebViewTarget, crate::webview::Placement)>,
    webview_focus: Option<WebViewTarget>,
    webview_hover: Option<WebViewTarget>,
    webview_capture: Option<WebViewTarget>,
    form_listeners: BTreeMap<PaneId, PaneForms>,
    webview_error: Option<String>,
    renderer: Renderer,
    size: (u32, u32, u32),
    cells: (u16, u16),
    grid_cells: (u16, u16),
    title: crate::status_line::WindowTitle,
    keyboard: crate::keyboard::Keyboard,
    ime_gate: Rc<crate::keyboard::LeaderImeGate>,
    timers: timers::Timers,
    focused: bool,
    stacked_under_taskbar: Option<HWND>,
    taskbar_order_pending: bool,
    overlay: modal_overlay::ModalOverlay,
    zoom_steps: i32,
    backdrop_override: Option<(Background, f32)>,
    pointer: pointer_capture::PointerCapture,
    modifiers: Modifiers,
    super_pressed: bool,
    wheel_remainder: f64,
    wheel_animation: Option<wheel::WheelAnimation>,
    wheel_step: Option<std::sync::mpsc::Receiver<()>>,
    scroll_pending: bool,
    options: Options,
    config_error: Option<String>,
    exit: bool,
    config_watcher: Option<PathWatcher>,
    // Renderer is declared first so its composition surface drops before the HWND.
    window: Arc<Window>,
}

impl Host {
    pub(super) fn open(
        window: Arc<Window>,
        renderer: Renderer,
        options: Options,
        proxy: EventLoopProxy<Wake>,
        ime_gate: Rc<crate::keyboard::LeaderImeGate>,
    ) -> Result<Self> {
        let hwnd = hwnd(&window)?;
        let dpi = window_dpi(&window);
        let (w, h) = window.inner_size().into();
        let (cols, rows) = grid_for_client(&renderer, w, h);
        let (shell_notifications, shell_events) = ShellNotifications::new(&options.shell_handlers);
        let dnd_proxy = proxy.clone();
        let notifications = Arc::new(TerminalNotifications {
            proxy: proxy.clone(),
            queued: AtomicBool::new(false),
            clipboard_write: Mutex::default(),
            clipboard_read: Default::default(),
            clipboard_owner: ClipboardOwner::start().map(Arc::new),
            shell_notifications,
            dnd: crate::dnd::DndHub::new(move || {
                let _ = dnd_proxy.send_event(Wake::KittyDnd);
            }),
        });
        let (session, forms) = spawn_terminal(
            &options,
            (
                options.command.clone(),
                options
                    .kitty_graphics
                    .for_local_pty(options.ssh_host.is_none()),
            ),
            &options.cwd,
            (cols, rows),
            renderer.cell_size(),
            FIRST_PANE_ID,
            notifications.clone(),
        )?;
        let program = options.ssh_host.clone().map_or_else(
            || PaneProgram::Local(options.command[0].clone()),
            PaneProgram::Ssh,
        );
        let session = Multiplexer::new(session, (cols, rows), options.cwd.clone(), program);
        let form_listeners = forms
            .into_iter()
            .map(|listener| (session.active_id(), listener))
            .collect();
        let config = proxy.clone();
        let watcher = options
            .config_path
            .as_deref()
            .map(|path| {
                PathWatcher::file(path, move || {
                    let _ = config.send_event(Wake::ConfigChanged);
                })
            })
            .transpose()?;
        // Reread after arming to cover changes during startup registration.
        if watcher.is_some() {
            let _ = proxy.send_event(Wake::ConfigChanged);
        }
        let mut host = Host {
            animations_enabled: motion::client_animations_enabled(),
            split_transition: None,
            presented_split: None,
            monitor: None,
            refresh_rate: crate::gui::refresh_rate(window.current_monitor().as_ref()),
            shortcuts: Rc::new(RefCell::new(ShortcutState::new(options.keys.clone()))),
            chrome: Default::default(),
            file_drag: dropped_files::FileDrag::default(),
            hwnd,
            notifications,
            clipboard_reads: Default::default(),
            shell_events,
            shell_event_error: None,
            cursor_color: None,
            output_proxy: proxy.clone(),
            session,
            session_end: None,
            webview: None,
            cli_form: None,
            socket_webviews: SocketWebViews::default(),
            webview_order: Vec::new(),
            presented_webviews: Vec::new(),
            webview_focus: None,
            webview_hover: None,
            webview_capture: None,
            form_listeners,
            webview_error: None,
            renderer,
            size: (w, h, dpi),
            cells: (cols, rows),
            grid_cells: (cols, rows),
            title: crate::status_line::WindowTitle::default(),
            keyboard: Default::default(),
            ime_gate,
            timers: timers::Timers::default(),
            focused: false,
            stacked_under_taskbar: None,
            taskbar_order_pending: true,
            overlay: modal_overlay::ModalOverlay::default(),
            zoom_steps: 0,
            backdrop_override: None,
            pointer: pointer_capture::PointerCapture::default(),
            modifiers: Modifiers::default(),
            super_pressed: false,
            wheel_remainder: 0.,
            wheel_animation: None,
            wheel_step: None,
            scroll_pending: false,
            options,
            config_error: None,
            exit: false,
            config_watcher: watcher,
            window: window.clone(),
        };
        host.update_refresh_rate(true);
        Ok(host)
    }

    pub(super) fn invalidate(&self) {
        self.window.request_redraw();
    }
}

fn inherited_named_pane_env() -> &'static [&'static str] {
    if std::env::var_os("LAZTTY_SESSION_ID").is_some()
        && std::env::var_os("LAZTTY_PANE_ID").is_some()
    {
        &NAMED_PANE_ENV
    } else {
        &[]
    }
}

fn spawn_terminal(
    options: &Options,
    launch: (Vec<String>, laztty_core::KittyGraphicsOptions),
    cwd: &std::path::Path,
    cells: (u16, u16),
    cell_size: (u32, u32),
    pane_id: PaneId,
    notifications: Arc<TerminalNotifications>,
) -> Result<(TerminalSession, Option<PaneForms>)> {
    let (command, kitty_graphics) = launch;
    let forms = PaneForms::start(notifications.proxy.clone())
        .map_err(|error| tracing::warn!("form IPC unavailable: {error:#}"))
        .ok();
    let child_env = forms.as_ref().map(PaneForms::child_env).unwrap_or_default();
    let env = PANE_IPC_ENV.map(|key| {
        let value = child_env
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str());
        (key, value)
    });
    let env: Vec<_> = env
        .into_iter()
        .chain(inherited_named_pane_env().iter().map(|&key| (key, None)))
        .collect();
    let clipboard = notifications
        .clipboard_owner
        .clone()
        .map(|owner| owner as Arc<dyn ClipboardBackend>);
    let session = TerminalSession::spawn_with_hooks(
        command,
        cells,
        cell_size,
        options.color_output,
        cwd,
        &env,
        TerminalHooks {
            notify: move |event| notifications.notify(pane_id, event),
            clipboard,
            kitty_graphics,
        },
    )
    .context("launch terminal process")?;
    options.launch_style().apply(&session);
    Ok((session, forms))
}

pub(crate) fn grid_for_client(renderer: &Renderer, w: u32, h: u32) -> (u16, u16) {
    let (cw, ch) = renderer.cell_size();
    let margins = renderer.card_inset() * 2;
    let w = w
        .saturating_sub(renderer.sidebar_width_for(w))
        .saturating_sub(margins);
    let h = h
        .saturating_sub(renderer.reserved_height())
        .saturating_sub(margins);
    (
        (w / cw).clamp(2, i16::MAX as u32) as u16,
        (h / ch).clamp(1, i16::MAX as u32) as u16,
    )
}
