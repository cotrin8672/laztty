use crate::gui::{create_gui_window, hwnd, window_dpi};
use crate::session_server::NAMED_PANE_ENV;
use laztty_core::lock_or_recover;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::ptr::{from_ref, null, null_mut};
use std::rc::Rc;
use std::time::{Duration, Instant};
#[cfg(test)]
mod chrome_tests;
mod clipboard_read;
#[cfg(test)]
mod clipboard_test;
pub(crate) mod compose;
mod copy_mode;
pub(crate) mod dividers;
pub(crate) mod dropped_files;
mod forms;
pub(crate) mod keyboard;
pub(crate) mod motion;
mod panes;
pub(crate) mod pointer;
mod shell_events;
mod socket_protocol;
mod socket_webview;
pub(crate) mod split_motion;
mod taskbar;
mod timers;
mod webview;
mod wheel;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::Receiver,
};

use crate::clipboard::{ClipboardOwner, get as get_clipboard, set as set_clipboard};
use crate::input_state::{Blink, Clicks};
use crate::keyboard::ShortcutState;
use crate::options::{Background, Options};
use crate::palette::CommandPalette;
use crate::session_wire::PaneEvent;
use crate::{
    config::{Action, LaunchTarget},
    watch::PathWatcher,
};
use anyhow::{Context, Result, ensure};
use dropped_files::DropHost;
use forms::{CliForm, PaneForms};
use laztty_core::{ClipboardBackend, Modifiers, TerminalEvent, TerminalHooks, TerminalSession};
use laztty_render::Renderer;
use laztty_session::{EndOutcome, FIRST_PANE_ID, Multiplexer, PaneId, PaneProgram, SshHost};
use laztty_surface::PANE_IPC_ENV;
use shell_events::ShellNotifications;
use socket_webview::SocketWebViews;
use webview::{PaneWebView, WebViewTarget};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Dwm::*,
        Gdi::{
            GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            ScreenToClient,
        },
    },
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
use winit::{
    dpi::PhysicalSize,
    event::WindowEvent as WinitEvent,
    event_loop::{ActiveEventLoop, EventLoopProxy},
    window::{CursorIcon, Fullscreen, Window},
};

const CONFIG_DELAY: Duration = Duration::from_millis(150);
const WEB_ASSETS_DELAY: Duration = Duration::from_millis(150);
const DRAG_INTERVAL: Duration = Duration::from_millis(50);
const SEARCH_DELAY: Duration = Duration::from_millis(100);
const CONFIRM_CLOSE: u32 = WM_APP + 7;
const NON_RUDE_WINDOW: *const u16 = windows_sys::w!("NonRudeHWND");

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

struct TerminalNotifications {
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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn show_error(text: &str) {
    tracing::error!("{text}");
    // SAFETY: Wide string buffers live for the duration of `MessageBoxW`.
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            wide("laztty").as_ptr(),
            MB_ICONERROR,
        );
    }
}

fn mark_windowed(hwnd: HWND) -> Result<()> {
    // Explorer would otherwise infer fullscreen from a screen-sized client
    // area. Set this before showing or resizing the window.
    ensure!(
        // SAFETY: `hwnd` is a live window handle and `NON_RUDE_WINDOW` is a static UTF-16 string.
        unsafe { SetPropW(hwnd, NON_RUDE_WINDOW, std::ptr::without_provenance_mut(1)) } != 0,
        "mark window for normal taskbar behavior: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn auto_hide_taskbar(monitor: HMONITOR) -> Option<HWND> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `monitor` is a valid HMONITOR and `info.cbSize` is initialized.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }

    for (edge, boundary, screen_boundary) in [
        (ABE_LEFT, info.rcWork.left, info.rcMonitor.left),
        (ABE_TOP, info.rcWork.top, info.rcMonitor.top),
        (ABE_RIGHT, info.rcWork.right, info.rcMonitor.right),
        (ABE_BOTTOM, info.rcWork.bottom, info.rcMonitor.bottom),
    ] {
        if boundary != screen_boundary {
            continue;
        }
        let mut bar = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: info.rcMonitor,
            ..Default::default()
        };
        // SAFETY: `bar.cbSize` and `bar.rc` are initialized for `ABM_GETAUTOHIDEBAREX`.
        let hwnd = unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) } as HWND;
        if !hwnd.is_null() {
            return Some(hwnd);
        }
    }
    None
}

// winit owns the HWND, message pump, lifecycle, capture, and pointer tracking.
// Keep native handling for terminal input details absent from its public events:
// physical control-key scans/repeats, IMM target clauses, legacy file drops,
// and native hit testing for the status row and undecorated resize edges.
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    id: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    reference: usize,
) -> LRESULT {
    // SAFETY: `reference` is the pinned `Box<WindowDispatch>` pointer registered with `SetWindowSubclass` and removed on drop.
    unsafe {
        let dispatch = &*(reference as *const WindowDispatch);
        match id {
            id if dispatch.taskbar.is_button_created(id) => {
                dispatch.enqueue(WindowEvent::TaskbarButtonCreated);
            }
            WM_DROPFILES => {
                if let Some((point, paths)) = crate::dnd::medium::take_drop(wp as isize) {
                    dispatch.enqueue(WindowEvent::FilesDropped(point, paths));
                }
                return 0;
            }
            WM_ERASEBKGND => {
                use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, FillRect, GetStockObject};
                // Clear the redirection bitmap beneath the premultiplied
                // DirectComposition visual so the system backdrop shows through.
                let mut rect = RECT::default();
                if GetClientRect(hwnd, &mut rect) != 0 {
                    FillRect(wp as _, &rect, GetStockObject(BLACK_BRUSH) as _);
                }
                return 1;
            }
            WM_NCCALCSIZE
                if !dispatch.window.is_decorated()
                    && IsZoomed(hwnd) == 0
                    && dispatch.window.fullscreen().is_none() =>
            {
                // winit removes every undecorated border; keep the terminal's
                // native resize frame on the left, right, and bottom.
                let mut frame = RECT::default();
                let style = WS_POPUP
                    | WS_BORDER
                    | WS_THICKFRAME
                    | WS_SYSMENU
                    | WS_MINIMIZEBOX
                    | WS_MAXIMIZEBOX;
                if AdjustWindowRectExForDpi(
                    &mut frame,
                    style,
                    0,
                    0,
                    (dispatch.window.scale_factor() * 96.).round() as u32,
                ) != 0
                {
                    let rect = &mut *(lp as *mut RECT);
                    rect.left -= frame.left;
                    rect.right -= frame.right;
                    rect.bottom -= frame.bottom;
                    return 0;
                }
            }
            WM_NCHITTEST => {
                let hit = DefSubclassProc(hwnd, id, wp, lp);
                if hit != HTCLIENT as isize {
                    return hit;
                }
                let mut point = POINT {
                    x: lp as i16 as i32,
                    y: (lp >> 16) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                if let Ok(model) = dispatch.model.try_borrow() {
                    let window = &dispatch.window;
                    let size = window.inner_size();
                    if !window.is_decorated()
                        && window.is_resizable()
                        && IsZoomed(hwnd) == 0
                        && window.fullscreen().is_none()
                    {
                        let dpi = window_dpi(window);
                        let top = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi);
                        if (0..top).contains(&point.y) {
                            let side = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                            return if point.x <= side {
                                HTTOPLEFT
                            } else if point.x >= size.width as i32 - side {
                                HTTOPRIGHT
                            } else {
                                HTTOP
                            } as isize;
                        }
                    }
                    let (maximize, caption) = match &*model {
                        Model::Direct(host) => (host.maximize_hit(point), host.caption_hit(point)),
                        Model::Attached(host) => {
                            (host.maximize_hit(point), host.caption_hit(point))
                        }
                    };
                    if maximize {
                        return HTMAXBUTTON as isize;
                    }
                    if caption {
                        return HTCAPTION as isize;
                    }
                }
                return hit;
            }
            WM_NCMOUSEMOVE => {
                // The top resize edge and the revealed caption report no client
                // moves. They still hold the title bar open.
                let mut point = POINT {
                    x: lp as i16 as i32,
                    y: (lp >> 16) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                // Ask for WM_NCMOUSELEAVE so leaving through the caption or a
                // resize edge dismisses the title bar without polling.
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
                dispatch.enqueue(WindowEvent::NonClientMove(point));
            }
            WM_NCMOUSELEAVE => dispatch.enqueue(WindowEvent::NonClientLeave),
            // The drawn Maximize button reports HTMAXBUTTON for snap layouts.
            // Skip the default caption-button tracking, which would paint a
            // legacy button, and maximize on release like a click.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wp == HTMAXBUTTON as usize => return 0,
            WM_NCLBUTTONUP if wp == HTMAXBUTTON as usize => {
                dispatch.enqueue(WindowEvent::MaximizeButton);
                return 0;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                dispatch.deliver(id, wp, lp);
                if id == WM_SYSKEYDOWN && wp as u16 == VK_F4 {
                    return 0;
                }
            }
            WM_UNICHAR if wp == 0xffff => return 1,
            WM_UNICHAR => {
                dispatch.deliver(id, wp, lp);
                return 0;
            }
            WM_CHAR | WM_SYSCHAR | WM_DISPLAYCHANGE => dispatch.deliver(id, wp, lp),
            WM_SETTINGCHANGE => dispatch.deliver(id, wp, 0),
            crate::session_wire::SESSION_CHANGED_MESSAGE => {
                dispatch.deliver(id, 0, 0);
                return 0;
            }
            WM_CAPTURECHANGED if lp as HWND != hwnd => {
                let _ = dispatch.proxy.send_event(Wake::PointerCancelled);
            }
            CONFIRM_CLOSE if IsWindowEnabled(hwnd) != 0 => {
                if MessageBoxW(
                    hwnd,
                    wide("Close this terminal?").as_ptr(),
                    wide("laztty").as_ptr(),
                    MB_YESNO | MB_ICONQUESTION,
                ) == IDYES
                {
                    let _ = dispatch.proxy.send_event(if wp == 1 {
                        Wake::CloseTab
                    } else {
                        Wake::ClosePane
                    });
                }
                return 0;
            }
            _ => (),
        }
        // Keep winit's key bookkeeping, capture, and leave tracking synchronized.
        DefSubclassProc(hwnd, id, wp, lp)
    }
}

impl Host {
    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) -> Result<()> {
        if fullscreen.is_some() {
            // SAFETY: `self.hwnd` is live and `NON_RUDE_WINDOW` is a static UTF-16 string.
            unsafe { RemovePropW(self.hwnd, NON_RUDE_WINDOW) };
        } else {
            mark_windowed(self.hwnd)?;
        }
        self.window.set_fullscreen(fullscreen);
        Ok(())
    }

    fn sync_taskbar_order(&mut self) {
        const STACK_ONLY: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        // SAFETY: `self.hwnd` is live and any returned taskbar HWND is passed only to `SetWindowPos`.
        unsafe {
            let foreground = GetForegroundWindow();
            let taskbar = if self.focused
                && foreground == self.hwnd
                && IsZoomed(self.hwnd) != 0
                && IsIconic(self.hwnd) == 0
                && self.window.fullscreen().is_none()
            {
                auto_hide_taskbar(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST))
                    .filter(|&hwnd| GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0)
            } else {
                None
            };

            if self.stacked_under_taskbar.is_some() && self.stacked_under_taskbar != taskbar {
                // Return to ordinary stacking as soon as focus or maximize is lost.
                let ordinary = foreground != self.hwnd
                    && !foreground.is_null()
                    && GetWindowLongW(foreground, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST == 0;
                let after = if ordinary { foreground } else { HWND_NOTOPMOST };
                if SetWindowPos(self.hwnd, after, 0, 0, 0, 0, STACK_ONLY) != 0 {
                    self.stacked_under_taskbar = None;
                }
            }
            if let Some(taskbar) = taskbar {
                // Reconcile the order if Explorer is still above ordinary windows
                // but below this one after a monitor or focus change.
                let mut above = GetWindow(taskbar, GW_HWNDPREV);
                while !above.is_null() {
                    if above == self.hwnd {
                        if SetWindowPos(self.hwnd, taskbar, 0, 0, 0, 0, STACK_ONLY) != 0 {
                            self.stacked_under_taskbar = Some(taskbar);
                        }
                        break;
                    }
                    above = GetWindow(above, GW_HWNDPREV);
                }
            }
        }
    }
}

impl Host {
    fn open(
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
            web_assets_deadline: None,
            renderer,
            size: (w, h, dpi),
            cells: (cols, rows),
            grid_cells: (cols, rows),
            title: crate::status_line::WindowTitle::default(),
            keyboard: Default::default(),
            ime_gate,
            clicks: Clicks::default(),
            drag_point: POINT { x: 0, y: 0 },
            drag_scroll: 0,
            config_deadline: None,
            search_deadline: None,
            image_deadline: None,
            drag_deadline: None,
            blink: Blink::default(),
            focused: false,
            stacked_under_taskbar: None,
            taskbar_order_pending: true,
            command_palette: None,
            search: None,
            copy_mode: false,
            copy_exit_key: None,
            zoom_steps: 0,
            backdrop_override: None,
            dragging: false,
            split_drag: None,
            sidebar_drag: None,
            hover_pane: None,
            hover_cell: None,
            link_cursor: false,
            pressed_link: None,
            modifiers: Modifiers::default(),
            super_pressed: false,
            pointer_position: None,
            pointer_inside: false,
            wheel_remainder: 0.,
            wheel_animation: None,
            wheel_step: None,
            scroll_pending: false,
            app_button: None,
            options,
            config_error: None,
            exit: false,
            config_watcher: watcher,
            window: window.clone(),
        };
        host.update_refresh_rate(true);
        Ok(host)
    }
}

pub(crate) fn set_acrylic(hwnd: HWND, enabled: bool) -> Result<()> {
    let backdrop = if enabled {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
    // SAFETY: `hwnd` is live and the attribute pointer/size match `DWMWA_SYSTEMBACKDROP_TYPE`.
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&backdrop as *const i32).cast(),
            4,
        );
        ensure!(
            hr >= 0,
            "Desktop Acrylic requires Windows 11 build 22621 or later (DWM {hr:#x})"
        );
    }
    Ok(())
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

struct Host {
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
    web_assets_deadline: Option<Instant>,
    renderer: Renderer,
    size: (u32, u32, u32),
    cells: (u16, u16),
    grid_cells: (u16, u16),
    title: crate::status_line::WindowTitle,
    keyboard: crate::keyboard::Keyboard,
    ime_gate: Rc<crate::keyboard::LeaderImeGate>,
    clicks: Clicks,
    drag_point: POINT,
    drag_scroll: i32,
    config_deadline: Option<Instant>,
    search_deadline: Option<Instant>,
    image_deadline: Option<Instant>,
    drag_deadline: Option<Instant>,
    blink: Blink,
    focused: bool,
    stacked_under_taskbar: Option<HWND>,
    taskbar_order_pending: bool,
    command_palette: Option<CommandPalette>,
    search: Option<laztty_core::HistorySearch>,
    copy_mode: bool,
    copy_exit_key: Option<u16>,
    zoom_steps: i32,
    backdrop_override: Option<(Background, f32)>,
    dragging: bool,
    split_drag: Option<dividers::SplitDrag>,
    sidebar_drag: Option<i64>,
    hover_pane: Option<PaneId>,
    hover_cell: Option<(u16, i32)>,
    link_cursor: bool,
    pressed_link: Option<String>,
    modifiers: Modifiers,
    super_pressed: bool,
    pointer_position: Option<POINT>,
    pointer_inside: bool,
    wheel_remainder: f64,
    wheel_animation: Option<wheel::WheelAnimation>,
    wheel_step: Option<std::sync::mpsc::Receiver<()>>,
    scroll_pending: bool,
    app_button: Option<pointer::AppButton>,
    options: Options,
    config_error: Option<String>,
    exit: bool,
    config_watcher: Option<PathWatcher>,
    // Renderer is declared first so its composition surface drops before the HWND.
    window: Arc<Window>,
}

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

enum Model {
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
    model: RefCell<Model>,
    outcome: Cell<(bool, Option<Instant>)>,
    pending: RefCell<VecDeque<WindowEvent>>,
    error: RefCell<Option<anyhow::Error>>,
    file_drop_target: RefCell<Option<dropped_files::Registration>>,
    /// A native drag from this window is in its modal loop.
    dragging: Cell<bool>,
    ime_gate: Rc<crate::keyboard::LeaderImeGate>,
    proxy: EventLoopProxy<Wake>,
    taskbar: taskbar::TaskbarProgress,
    window: Arc<Window>,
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

    fn deliver(&self, id: u32, wp: WPARAM, lp: LPARAM) {
        self.enqueue(WindowEvent::Message(id, wp, lp));
    }

    fn enqueue(&self, event: WindowEvent) {
        self.pending.borrow_mut().push_back(event);
        self.drain();
    }

    fn drain(&self) {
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

impl Host {
    /// The revealed title bar around its buttons drags the window.
    fn caption_hit(&self, point: POINT) -> bool {
        let blocked = self.dragging || self.app_button.is_some() || self.split_drag.is_some();
        crate::window_state::chrome_caption_hit(&self.window, &self.chrome, blocked, point)
    }

    /// The revealed Maximize button, reported to Windows for snap layouts.
    fn maximize_hit(&self, point: POINT) -> bool {
        let blocked = self.dragging || self.app_button.is_some() || self.split_drag.is_some();
        crate::window_state::chrome_maximize_hit(&self.window, &self.chrome, blocked, point)
    }

    fn title_bar_enabled(&self) -> bool {
        crate::window_state::title_bar_enabled(&self.window)
    }

    /// Follow the pointer for the title bar unless a terminal gesture owns it.
    fn chrome_pointer(&mut self, point: Option<POINT>) {
        let blocked = self.dragging || self.app_button.is_some() || self.split_drag.is_some();
        if crate::window_state::chrome_pointer_moved(
            &mut self.chrome,
            point,
            blocked,
            Instant::now(),
        ) {
            self.invalidate();
        }
    }

    fn event(&mut self, event: WindowEvent) -> Result<()> {
        // Native move/resize loops can dispatch events without returning to
        // about_to_wait. Service elapsed work on those events as well.
        self.run_due_timers(Instant::now());
        match event {
            WindowEvent::CheckDeadlines | WindowEvent::TaskbarButtonCreated => (),
            WindowEvent::FilesDropped(point, paths) => self.legacy_file_drop(point, paths)?,
            WindowEvent::NonClientMove(point) => self.chrome_pointer(Some(point)),
            WindowEvent::NonClientLeave => self.chrome_pointer(None),
            WindowEvent::MaximizeButton => crate::chrome::press_window_button(
                &self.window,
                self.hwnd,
                crate::chrome::WindowButton::Maximize,
            ),
            WindowEvent::FlushKeyboard => self.flush_keyboard(true)?,
            WindowEvent::Wake(Wake::PointerCancelled) => {
                // ReleaseCapture precedes winit's public button-up event. A new
                // gesture may already have captured again before this wake.
                // SAFETY: `GetCapture` takes no parameters and returns the current capture HWND or null.
                if unsafe { GetCapture() } != self.hwnd {
                    self.webview_capture_lost();
                    self.cancel_pointer();
                }
            }
            WindowEvent::Wake(Wake::Exit)
            | WindowEvent::Winit(WinitEvent::CloseRequested | WinitEvent::Destroyed) => {
                self.exit = true
            }
            WindowEvent::Wake(Wake::Output) => {
                self.notifications.queued.store(false, Ordering::Release);
                self.poll_clipboard();
                self.poll_shell_events();
                if self.exit {
                    return Ok(());
                }
                self.session.drain_inactive();
                self.retire_exited()?;
                if self.exit {
                    return Ok(());
                }
                self.advance_form_anchor(Instant::now());
                self.drain_socket_placements();
                self.update_socket_compositing();
                self.advance_hidden_socket_webview();
                if self.search.as_ref().is_some_and(|s| !s.query().is_empty()) {
                    // Coalesce live history rescans. Output notifications remain
                    // held until the next snapshot, so input stays responsive.
                    self.search_deadline = Some(Instant::now() + SEARCH_DELAY);
                } else {
                    self.invalidate();
                }
            }
            WindowEvent::Wake(Wake::ConfigChanged) => {
                self.config_deadline = Some(Instant::now() + CONFIG_DELAY);
            }
            WindowEvent::Wake(Wake::WebAssetsChanged) => {
                self.web_assets_deadline = Some(Instant::now() + WEB_ASSETS_DELAY);
            }
            WindowEvent::Wake(Wake::WebView) => self.poll_webview()?,
            WindowEvent::Wake(Wake::KittyDnd) => self.handle_dnd_events(),
            WindowEvent::Wake(Wake::FormRequest) => self.poll_form_requests(),
            WindowEvent::Wake(Wake::ClosePane) => self.close_active_pane()?,
            WindowEvent::Wake(Wake::CloseTab) => self.close_active_tab()?,
            WindowEvent::Winit(
                event @ (WinitEvent::CursorMoved { .. }
                | WinitEvent::MouseInput { .. }
                | WinitEvent::MouseWheel { .. }
                | WinitEvent::ModifiersChanged(_)
                | WinitEvent::CursorLeft { .. }),
            ) => self.pointer_event(event)?,
            WindowEvent::Winit(WinitEvent::RedrawRequested) => {
                if std::mem::take(&mut self.taskbar_order_pending) {
                    self.sync_taskbar_order();
                }
                self.retire_exited()?;
                if !self.exit {
                    self.paint()?;
                }
            }
            WindowEvent::Winit(WinitEvent::Resized(_) | WinitEvent::ScaleFactorChanged { .. }) => {
                self.resize(false)?;
                self.taskbar_order_pending = true;
            }
            WindowEvent::Winit(WinitEvent::Occluded(false)) => self.invalidate(),
            WindowEvent::Winit(WinitEvent::Focused(focused)) => {
                self.focused = focused;
                self.taskbar_order_pending = focused;
                if !focused && self.stacked_under_taskbar.is_some() {
                    self.sync_taskbar_order();
                }
                if !focused {
                    self.renderer.reset_cursor_animation();
                    self.flush_keyboard(true)?;
                    if self.exit {
                        return Ok(());
                    }
                    self.release_kitty_keys()?;
                    self.shortcuts.borrow_mut().leader_deadline = None;
                    self.modifiers = Modifiers::default();
                    self.super_pressed = false;
                    self.cancel_pointer();
                    self.keyboard.reset_focus();
                    crate::keyboard::cancel_ime_composition(self.hwnd);
                }
                self.blink.stop();
                self.invalidate();
                self.session.focus(focused)?;
                self.keyboard.clear_surrogate();
            }
            WindowEvent::Winit(WinitEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            }) => {
                if !self.copy_mode
                    && !is_synthetic
                    && event.state == winit::event::ElementState::Pressed
                {
                    self.wheel_animation = None;
                }
                self.keyboard(event, is_synthetic)?;
            }
            WindowEvent::Winit(WinitEvent::Ime(event)) => {
                if !self.copy_mode {
                    self.wheel_animation = None;
                }
                self.ime(event)?;
            }
            WindowEvent::Winit(WinitEvent::Moved(_))
            | WindowEvent::Message(WM_DISPLAYCHANGE, _, _) => {
                self.update_refresh_rate(matches!(event, WindowEvent::Message(..)));
                self.webview_parent_moved();
                self.taskbar_order_pending = true;
                self.invalidate();
                if self.hover_cell.is_some() {
                    self.refresh_hover_position();
                    self.invalidate();
                }
                if self.keyboard.composing {
                    self.invalidate();
                }
            }
            WindowEvent::Message(WM_SETTINGCHANGE, _, _) => {
                if !crate::window_state::apply_setting_change(
                    &mut self.animations_enabled,
                    &mut self.split_transition,
                    &mut self.renderer,
                ) {
                    self.settle_wheel_animation();
                }
                self.invalidate();
            }
            WindowEvent::Message(crate::session_wire::SESSION_CHANGED_MESSAGE, _, _) => (),
            WindowEvent::Message(id, wp, lp) => {
                if !self.copy_mode {
                    self.wheel_animation = None;
                }
                self.native_keyboard(id, wp, lp)?;
            }
            WindowEvent::Winit(_) => (),
        }
        Ok(())
    }

    fn invalidate(&self) {
        self.window.request_redraw();
    }

    fn reload(&mut self, force: bool) {
        if let Some(watcher) = &mut self.config_watcher
            && let Err(error) = watcher.refresh()
        {
            tracing::warn!("{error:#}");
        }
        if self.options.config_path.is_none() {
            return;
        }
        let source = match self.options.read_config_source() {
            Ok(source) => Some(source),
            Err(error) => {
                if !force {
                    tracing::warn!("{error:#}");
                    self.config_error = Some(
                        format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " "),
                    );
                    self.invalidate();
                    return;
                }
                None
            }
        };
        if !force
            && self.config_error.is_none()
            && let Some(source) = &source
            && self.options.config_text == *source
        {
            return;
        }
        let result = self.apply_config(force, source);
        if result.is_ok()
            && let Some(watcher) = &mut self.config_watcher
        {
            if let Err(error) = watcher.refresh() {
                tracing::warn!("{error:#}");
            } else if !self.options.config_is_unchanged() {
                self.config_deadline = Some(Instant::now() + CONFIG_DELAY);
            }
        }
        self.config_error = result.err().map(|error| {
            tracing::warn!("{error:#}");
            format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " ")
        });
        self.invalidate();
    }

    fn apply_config(&mut self, force: bool, preloaded: Option<Option<String>>) -> Result<()> {
        let mut new = match preloaded {
            Some(text) => self.options.reload_with_source(text)?,
            None => self.options.reload()?,
        };
        if self.options.config_text.is_some() && new.config_text.is_none() {
            anyhow::bail!("configuration file disappeared");
        }
        let previous = self.backdrop().0;
        new.apply_backdrop(previous, |enable| set_acrylic(self.hwnd, enable))?;
        let old_acrylic = previous == Background::Acrylic;
        let acrylic = new.background == Background::Acrylic;
        let dpi = window_dpi(&self.window);
        let (zoom_steps, font_size) =
            scaled_font_size(new.font_size, self.zoom_steps, new.font_zoom_factor);
        if let Err(error) =
            self.renderer
                .reconfigure(dpi, new.opacity, new.font.as_deref(), font_size)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(self.hwnd, old_acrylic);
            }
            return Err(error.into());
        }
        if self.options.resize_only != new.resize_only {
            self.window.set_decorations(!new.resize_only);
        }
        self.renderer.set_pane_cards(acrylic);
        self.renderer
            .set_sidebar_columns(new.status_line.tab_max_width.get());
        self.resize(true)?;
        self.renderer
            .set_pane_focus_glow(new.palette.pane_focus_glow());
        let style = new.launch_style();
        if new.palette.foreground != self.options.palette.foreground
            || new.palette.background != self.options.palette.background
            || new.palette.ansi != self.options.palette.ansi
        {
            self.session
                .for_each(|session| style.apply_palette(session));
        }
        self.session.for_each(|session| style.apply_cursor(session));
        self.zoom_steps = zoom_steps;
        self.backdrop_override = None;
        self.renderer.set_synthetic_bold(new.synthetic_bold);
        let webview_changed = self.options.webview != new.webview;
        self.options = new;
        self.notifications
            .shell_notifications
            .update(&self.options.shell_handlers);
        self.shell_event_error = None;
        self.cursor_color = None;
        *self.shortcuts.borrow_mut() = ShortcutState::new(self.options.keys.clone());
        self.refresh_webview_shortcuts();
        if webview_changed {
            self.configure_webview();
        } else if force {
            self.reload_webview();
        }
        Ok(())
    }

    fn resize(&mut self, refit: bool) -> Result<()> {
        let (w, h) = self.window.inner_size().into();
        let dpi = window_dpi(&self.window);
        self.update_socket_panes();
        if self.window.is_minimized() == Some(true) {
            crate::window_state::reset_minimized_motion(
                &mut self.chrome,
                &mut self.blink,
                &mut self.split_transition,
                &mut self.presented_split,
                &mut self.renderer,
            );
            self.image_deadline = None;
            self.cancel_wheel_animation();
            self.place_webview((0, 0));
            return Ok(());
        }
        let geometry_changed = (w, h, dpi) != self.size;
        if geometry_changed || refit {
            self.cancel_wheel_animation();
        }
        if w == 0 || h == 0 || (!refit && !geometry_changed) {
            self.place_webview((w, h));
            return Ok(());
        }
        // When maximize and fullscreen share the same client rectangle, keep
        // the grid origin through the transition and subsequent font changes.
        if geometry_changed || self.window.fullscreen().is_none() {
            self.renderer
                .set_fullscreen_layout(self.window.fullscreen().is_some());
        }
        self.renderer.resize(w, h, dpi)?;
        self.size = (w, h, dpi);
        let cell_size = self.renderer.cell_size();
        let cells = grid_for_client(&self.renderer, w, h);
        self.grid_cells = cells;
        self.session.resize_all(cells, cell_size)?;
        let rect = self.session.active_rect();
        self.cells = (rect.w.max(2), rect.h.max(1));
        self.check_split_layout();
        if self.hover_cell.is_some() {
            self.refresh_hover_position();
        }
        self.place_webview((w, h));
        self.invalidate();
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        if self.window.is_minimized() == Some(true) {
            crate::window_state::reset_minimized_motion(
                &mut self.chrome,
                &mut self.blink,
                &mut self.split_transition,
                &mut self.presented_split,
                &mut self.renderer,
            );
            self.image_deadline = None;
            self.cancel_wheel_animation();
            return Ok(());
        }
        self.advance_wheel_frame(Instant::now());
        if self.hover_cell.is_some() {
            self.refresh_hover_position();
        }
        let overscan = self.scroll_phase_enabled(self.session.active_id());
        let (mut frame, mut link_cursor) = if let Some(search) = &mut self.search {
            (self.session.search_snapshot(search), false)
        } else if let Some((col, row)) = self.hover_cell
            && self.hover_pane == Some(self.session.active_id())
            && self.command_palette.is_none()
            && !self.copy_mode
            && !self.dragging
        {
            self.session.displayed_frame_at_pointer(col, row, overscan)
        } else {
            (self.session.frame_with_overscan(overscan), false)
        };
        if let Some(id) = self.hover_pane.filter(|id| *id != self.session.active_id())
            && let Some((col, row)) = self.hover_cell
            && let Some(session) = self.session.session(id)
            && !self.dragging
            && self.app_button.is_none()
        {
            link_cursor = !session.display_modes().mouse_reporting
                && session.displayed_pointer_is_link(col, row);
        }
        let tabs: Vec<_> = self
            .session
            .tab_info()
            .enumerate()
            .map(|(index, tab)| crate::status_line::TabLabel {
                index,
                active: tab.active,
                directory: tab.directory,
                program: tab.program,
                program_status: tab.program_status,
                progress: tab.progress,
                ssh_host: tab.ssh_host,
            })
            .collect();
        if self.link_cursor != link_cursor {
            self.link_cursor = link_cursor;
            self.window.set_cursor(if link_cursor {
                CursorIcon::Pointer
            } else {
                CursorIcon::Text
            });
        }
        // Before composing: WebViews clip against the current title bar overlay.
        let chrome_frame = crate::chrome::ChromeFrame {
            tabs: &tabs,
            options: self.options.status_line,
            foreground: self.options.palette.foreground.unwrap_or(frame.default_fg),
            dpi: self.size.2,
            maximized: self.window.is_maximized(),
            title_bar: self.title_bar_enabled(),
            animate: self.animations_enabled,
        };
        self.chrome.paint(
            &mut self.renderer,
            (self.size.0, self.size.1),
            chrome_frame,
            Instant::now(),
        );
        let program_status = tabs
            .iter()
            .find(|tab| tab.active)
            .and_then(|tab| tab.program_status.as_deref());
        let ssh_host = self.session.active_ssh_host().map(SshHost::as_str);
        if let Some(title) = self.title.update(&frame.title, program_status, ssh_host) {
            self.window.set_title(&title);
        }
        self.color_frame_selection(&mut frame);
        if let Some(palette) = &self.command_palette {
            palette.draw(&mut frame);
        }
        if let Some(search) = &self.search {
            let fg = self
                .options
                .palette
                .selection_fg
                .unwrap_or(frame.default_bg);
            let bg = self
                .options
                .palette
                .selection_bg
                .unwrap_or(frame.default_fg);
            crate::search::draw(search, &mut frame, fg, bg);
        }
        if let Some(preedit) = &self.keyboard.preedit {
            preedit.paint(&mut frame, self.options.palette.compose_cursor);
        }
        self.present_panes(frame)
    }

    fn copy(&self) -> bool {
        let Some(text) = self.session.selection_text() else {
            return false;
        };
        set_clipboard(self.notifications.clipboard_hwnd(self.hwnd), &text);
        true
    }

    fn clear_selection(&mut self) {
        self.session.clear_selection();
        if self.blink.on_input(Instant::now()) {
            self.invalidate();
        }
    }

    fn backdrop(&self) -> (Background, f32) {
        self.backdrop_override
            .unwrap_or((self.options.background, self.options.opacity))
    }

    fn zoom_by(&mut self, delta: Option<i32>) -> Result<()> {
        let dpi = window_dpi(&self.window);
        let opacity = self.backdrop().1;
        if crate::gui::zoom_font(
            &mut self.renderer,
            &self.options,
            &mut self.zoom_steps,
            delta,
            dpi,
            opacity,
        )? {
            self.resize(true)?;
        }
        Ok(())
    }

    fn toggle_backdrop(&mut self) -> Result<()> {
        let current = self.backdrop().0;
        self.backdrop_override = Some(crate::gui::toggle_backdrop(
            &mut self.renderer,
            &self.options,
            self.hwnd,
            current,
        )?);
        self.invalidate();
        Ok(())
    }

    fn refresh_hover_position(&mut self) {
        let hover = self
            .pointer_position
            .filter(|_| self.pointer_inside)
            .and_then(|point| self.pane_at_pointer(point));
        self.hover_pane = hover.map(|(pane, _)| pane.id);
        self.hover_cell = hover.map(|(_, cell)| cell);
    }

    fn pointer_cell(&self, pt: POINT) -> (u16, i32, bool) {
        let (cw, ch) = self.renderer.cell_size();
        let pane = self.pane_grid(self.session.active_id(), self.session.active_rect());
        let (x, y) = pane.local_pixel((pt.x, pt.y));
        let clamped_x = x.max(0) as u32;
        let right = x >= 0
            && (clamped_x >= cw * u32::from(self.cells.0) || clamped_x % cw >= cw.div_ceil(2));
        let y = y.clamp(0, i64::from(self.cells.1) * i64::from(ch) - 1);
        let row = pointer::shifted_row(y, ch, self.scroll_pixels(self.session.active_id()));
        (
            (clamped_x / cw).min(u32::from(self.cells.0 - 1)) as u16,
            row,
            right,
        )
    }

    fn extend_drag(&self) {
        let (col, row, right) = self.pointer_cell(self.drag_point);
        self.session.selection_extend_at(col, row, right);
    }

    fn set_drag_scroll(&mut self, amount: i32) {
        if self.drag_scroll == amount {
            return;
        }
        if amount == 0 {
            self.drag_deadline = None;
        } else if self.drag_scroll == 0 {
            self.drag_deadline = Some(Instant::now() + DRAG_INTERVAL);
        }
        self.drag_scroll = amount;
    }

    fn spawn_window(&self, entry: Option<LaunchTarget<'_>>) -> Result<()> {
        let base = self.session.active_directory();
        let cwd = match entry {
            Some(LaunchTarget::Command(item)) => item
                .cwd
                .as_ref()
                .map_or_else(|| base.clone(), |path| base.join(path)),
            _ => base,
        };
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let mut child = std::process::Command::new(std::env::current_exe()?);
        child.args(&self.options.window_args).arg("--cwd").arg(cwd);
        for key in PANE_IPC_ENV
            .into_iter()
            .chain(inherited_named_pane_env().iter().copied())
        {
            child.env_remove(key);
        }
        match entry {
            Some(LaunchTarget::Command(item)) => {
                child.arg("--").args(&item.args);
            }
            Some(LaunchTarget::Ssh(host)) => {
                child.arg("--ssh").arg(host.as_str());
            }
            None => {}
        }
        child.spawn().context("start new terminal window")?;
        Ok(())
    }

    fn perform(&mut self, action: Action) -> Result<()> {
        if !matches!(action, Action::SetCursorColor { .. }) {
            self.cancel_wheel_animation();
        }
        match action {
            Action::SetCursorColor { color } => {
                self.cursor_color = color.as_deref().map(crate::config::parse_rgb).transpose()?;
                self.invalidate();
            }
            Action::SpawnTab | Action::SpawnCommandInNewTab(_) | Action::SpawnSshInNewTab(_) => {
                let entry = match &action {
                    Action::SpawnCommandInNewTab(entry) => Some(LaunchTarget::Command(entry)),
                    Action::SpawnSshInNewTab(entry) => Some(LaunchTarget::Ssh(&entry.host)),
                    _ => None,
                };
                if let Err(error) = self.open_session(entry, None) {
                    self.config_error = Some(format!("New tab: {error:#}"));
                    self.invalidate();
                }
            }
            Action::SplitPane(direction) => {
                if let Err(error) = self.open_session(None, Some(direction)) {
                    self.config_error = Some(format!("Split pane: {error:#}"));
                    self.invalidate();
                }
            }
            Action::ActivatePaneDirection(direction) => {
                if let Some(id) = self.session.neighbor(direction.into()) {
                    self.activate_pane(id)?;
                }
            }
            Action::AdjustPaneSize(direction, amount) => {
                if self
                    .session
                    .adjust_active_split(direction.into(), i32::from(amount))
                {
                    self.relayout_sessions()?;
                    self.invalidate();
                }
            }
            Action::AdjustSidebarWidth(columns) => {
                if self
                    .renderer
                    .adjust_sidebar(i32::from(columns), self.size.0)
                {
                    self.relayout_sessions()?;
                    self.invalidate();
                }
            }
            Action::ActivateTabRelative(delta) => {
                self.activate_tab(self.session.relative_tab(delta))?
            }
            Action::ActivateTab(index) => {
                if let Some(index) = self.session.tab_index(index) {
                    self.activate_tab(index)?;
                }
            }
            Action::ActivateKeyTable(activation) => {
                self.shortcuts.borrow_mut().key_tables.push(activation)
            }
            Action::PopKeyTable => {
                self.shortcuts.borrow_mut().key_tables.pop();
            }
            Action::ReleaseWebViewFocus => self.restore_terminal_focus(),
            Action::CloseCurrentTab(confirm) => {
                if confirm {
                    // SAFETY: `self.hwnd` is live and `CONFIRM_CLOSE` carries only integer parameters.
                    unsafe {
                        PostMessageW(self.hwnd, CONFIRM_CLOSE, 1, 0);
                    }
                } else {
                    self.close_active_tab()?;
                }
            }
            Action::ActivateCopyMode => {
                if !self.dragging && self.app_button.is_none() {
                    self.renderer.reset_cursor_animation();
                    self.copy_mode = true;
                    self.wheel_remainder = 0.;
                    self.session.copy_command(laztty_core::CopyCommand::Start);
                }
            }
            Action::ClearScrollback => {
                self.session.clear_scrollback();
                self.pressed_link = None;
                self.refresh_hover_position();
            }
            Action::Search => {
                if !self.dragging && self.app_button.is_none() {
                    self.search = Some(self.session.begin_search());
                    self.wheel_remainder = 0.;
                    self.invalidate();
                }
            }
            Action::SpawnWindow
            | Action::SpawnCommandInNewWindow(_)
            | Action::SpawnSshInNewWindow(_) => {
                let command = match &action {
                    Action::SpawnCommandInNewWindow(command) => {
                        Some(LaunchTarget::Command(command))
                    }
                    Action::SpawnSshInNewWindow(entry) => Some(LaunchTarget::Ssh(&entry.host)),
                    _ => None,
                };
                if let Err(error) = self.spawn_window(command) {
                    show_error(&format!("{error:#}"));
                }
                self.invalidate();
            }
            Action::ActivateCommandPalette | Action::ShowLauncher => {
                if !self.dragging && self.app_button.is_none() {
                    self.command_palette = Some(if matches!(action, Action::ShowLauncher) {
                        CommandPalette::launcher(&self.options.keys, &self.options.launch_menu)
                    } else {
                        CommandPalette::new(&self.options.keys)
                    });
                    self.wheel_remainder = 0.;
                    self.invalidate();
                }
            }
            Action::CopyTo => {
                self.copy();
            }
            Action::CopyOrInterrupt => {
                if !self.copy() {
                    self.interrupt()?;
                }
            }
            Action::PasteFrom => {
                if self.session.clipboard_paste_events()
                    && let Some(clipboard) = &self.notifications.clipboard_owner
                {
                    let contents = clipboard.snapshot();
                    if !contents.is_empty() {
                        self.clear_selection();
                        self.session.paste_clipboard(contents)?;
                    }
                } else if let Some(s) = get_clipboard(self.hwnd) {
                    self.clear_selection();
                    self.session.paste(&s)?;
                }
            }
            Action::SendString(s) => {
                self.clear_selection();
                self.session.text(&s)?;
            }
            Action::ScrollByLine(lines) => {
                self.session.scroll(-i32::from(lines));
            }
            Action::ScrollByPrompt(prompts) => self.session.scroll_by_prompt(prompts),
            Action::ScrollByPage(pages) => {
                self.session
                    .scroll(-i32::from(pages) * i32::from(self.cells.1));
            }
            Action::ReloadConfiguration => self.reload(true),
            Action::CloseCurrentPane(confirm) => {
                if confirm {
                    // SAFETY: `self.hwnd` is live and `CONFIRM_CLOSE` carries only integer parameters.
                    unsafe {
                        PostMessageW(self.hwnd, CONFIRM_CLOSE, 0, 0);
                    }
                } else {
                    self.close_active_pane()?;
                }
            }
            Action::MinimizeWindow => self.window.set_minimized(true),
            Action::ToggleMaximizeWindow => {
                if self.window.fullscreen().is_some() {
                    self.set_fullscreen(None)?;
                }
                self.window.set_maximized(!self.window.is_maximized());
                self.resize(true)?;
                self.taskbar_order_pending = true;
            }
            Action::ToggleFullScreen => {
                let fullscreen = self
                    .window
                    .fullscreen()
                    .is_none()
                    .then_some(Fullscreen::Borderless(None));
                self.set_fullscreen(fullscreen)?;
                self.resize(true)?;
                self.taskbar_order_pending = true;
            }
            Action::IncreaseFontSize => self.zoom_by(Some(1))?,
            Action::DecreaseFontSize => self.zoom_by(Some(-1))?,
            Action::ResetFontSize => self.zoom_by(None)?,
            Action::ToggleBackdrop => {
                if let Err(error) = self.toggle_backdrop() {
                    self.config_error = Some(format!("Backdrop: {error:#}"));
                    self.invalidate();
                }
            }
            Action::DisableDefaultAssignment | Action::KeyCallback(_) => (),
        }
        Ok(())
    }
}

fn open_web_link(hwnd: HWND, url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    // SAFETY: `hwnd` is live and all UTF-16 string pointers remain valid through `ShellExecuteW`.
    unsafe {
        let result = ShellExecuteW(
            hwnd,
            windows_sys::w!("open"),
            wide(url).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
        if result as isize <= 32 {
            MessageBoxW(
                hwnd,
                wide("Windows could not open this web link.").as_ptr(),
                windows_sys::w!("laztty"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

pub(crate) fn scaled_font_size(base: f32, step: i32, factor: f64) -> (i32, f32) {
    let base = f64::from(base);
    let min = base.min(1.);
    let max = 256.;
    let step = step.clamp(
        (min / base).log(factor).floor() as i32,
        (max / base).log(factor).ceil() as i32,
    );
    (step, (base * factor.powi(step)).clamp(min, max) as f32)
}

#[cfg(test)]
#[test]
fn configured_font_zoom_keeps_the_base_size_and_limits() {
    assert_eq!(scaled_font_size(10., 0, 1.25), (0, 10.));
    assert_eq!(scaled_font_size(10., 1, 1.25), (1, 12.5));
    assert_eq!(scaled_font_size(10., -1, 1.25), (-1, 8.));
    assert_eq!(scaled_font_size(10., i32::MAX, 1.01).1, 256.);
    assert_eq!(scaled_font_size(10., i32::MIN, 1.01).1, 1.);
}

fn is_window_drag_chord(mods: Modifiers, win: bool) -> bool {
    !mods.alt && ((mods.ctrl && mods.shift && !win) || (!mods.ctrl && !mods.shift && win))
}
