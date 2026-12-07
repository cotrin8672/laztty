use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::ptr::{from_ref, null, null_mut};
use std::rc::Rc;
use std::time::{Duration, Instant};
#[cfg(test)]
mod chrome_tests;
#[cfg(test)]
mod clipboard_test;
mod compose;
mod copy_mode;
mod dropped_files;
mod forms;
mod keyboard;
mod multiplexer;
mod pointer;
mod socket_protocol;
mod socket_webview;
mod webview;
mod wheel;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use crate::clipboard::{ClipboardOwner, get as get_clipboard, set as set_clipboard};
use crate::input_state::{Blink, Clicks, take_due};
use crate::options::{Background, Options};
use crate::palette::CommandPalette;
use crate::{config::Action, watch::ConfigWatcher};
use anyhow::{Context, Result, ensure};
use forms::{CliForm, PaneForms};
use keyboard::ShortcutState;
use laztty_core::{
    ClipboardBackend, Key, Modifiers, MouseButton, TerminalEvent, TerminalHooks, TerminalSession,
};
use laztty_render::Renderer;
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, PIPE_ENV, TOKEN_ENV};
use multiplexer::{Multiplexer, PaneId};
use socket_webview::SocketWebViews;
use webview::{PaneWebView, WebViewTarget};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Dwm::*,
        Gdi::{
            GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
            MonitorFromWindow, ScreenToClient,
        },
    },
    UI::{HiDpi::*, Input::Ime::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
use winit::{
    application::ApplicationHandler,
    dpi::{PhysicalPosition, PhysicalSize},
    event::{Ime, StartCause, WindowEvent as WinitEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    platform::windows::WindowAttributesExtWindows,
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{CursorIcon, Fullscreen, Theme, Window, WindowId},
};

const CONFIG_DELAY: Duration = Duration::from_millis(150);
const WEB_ASSETS_DELAY: Duration = Duration::from_millis(150);
const DRAG_INTERVAL: Duration = Duration::from_millis(50);
const SEARCH_DELAY: Duration = Duration::from_millis(100);
const DEFAULT_REFRESH_RATE: u32 = 60;
const CONFIRM_CLOSE: u32 = WM_APP + 7;
const PANE_IPC_ENV: [&str; 4] = [PIPE_ENV, TOKEN_ENV, ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV];

#[derive(Clone, Copy)]
enum Wake {
    Output,
    ConfigChanged,
    WebAssetsChanged,
    WebView,
    FormRequest,
    Exit,
    PointerCancelled,
    ClosePane,
    CloseTab,
}

#[derive(Default)]
struct TerminalNotifications {
    queued: AtomicBool,
    clipboard_write: Mutex<Option<String>>,
    clipboard_owner: Option<Arc<ClipboardOwner>>,
}

impl TerminalNotifications {
    fn notify(&self, proxy: &EventLoopProxy<Wake>, event: TerminalEvent) {
        if let TerminalEvent::ClipboardWrite(text) = event {
            *self.clipboard_write.lock().unwrap() = Some(text);
        }
        if !self.queued.swap(true, Ordering::AcqRel) {
            let _ = proxy.send_event(Wake::Output);
        }
    }

    fn apply_clipboard(&self, hwnd: HWND) {
        let text = self.clipboard_write.lock().unwrap().take();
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
    eprintln!("laztty: {text}");
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            wide("laztty").as_ptr(),
            MB_ICONERROR,
        );
    }
}

fn taskbar_work_area(monitor: HMONITOR) -> Option<(RECT, RECT, HWND)> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }

    let screen = info.rcMonitor;
    let mut work = info.rcWork;
    let mut taskbar = None;
    for (edge, boundary, screen_boundary, inset) in [
        (ABE_LEFT, &mut work.left, screen.left, 2),
        (ABE_TOP, &mut work.top, screen.top, 2),
        (ABE_RIGHT, &mut work.right, screen.right, -2),
        (ABE_BOTTOM, &mut work.bottom, screen.bottom, -2),
    ] {
        if *boundary != screen_boundary {
            continue;
        }
        let mut bar = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: screen,
            ..Default::default()
        };
        let hwnd = unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) } as HWND;
        if !hwnd.is_null() {
            *boundary += inset;
            taskbar.get_or_insert(hwnd);
        }
    }
    taskbar.map(|hwnd| (work, screen, hwnd))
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
    unsafe {
        let dispatch = &*(reference as *const WindowDispatch);
        match id {
            WM_DROPFILES => {
                if let Some((point, paths)) = dropped_files::take_drop(wp as _) {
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
            WM_GETMINMAXINFO
                if !dispatch.window.is_decorated() && dispatch.window.fullscreen().is_none() =>
            {
                let result = DefSubclassProc(hwnd, id, wp, lp);
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if let Some((work, screen, _)) = taskbar_work_area(monitor) {
                    // The resize frame also participates in hit testing. Keep
                    // the entire maximized HWND clear of the reveal strip.
                    let limits = &mut *(lp as *mut MINMAXINFO);
                    limits.ptMaxPosition = POINT {
                        x: work.left - screen.left,
                        y: work.top - screen.top,
                    };
                    limits.ptMaxSize = POINT {
                        x: work.right - work.left,
                        y: work.bottom - work.top,
                    };
                }
                return result;
            }
            WM_NCCALCSIZE
                if wp != 0
                    && !dispatch.window.is_decorated()
                    && IsZoomed(hwnd) != 0
                    && dispatch.window.fullscreen().is_none() =>
            {
                let params = lp as *mut NCCALCSIZE_PARAMS;
                let monitor = MonitorFromRect(&(*params).rgrc[0], MONITOR_DEFAULTTONEAREST);
                let result = DefSubclassProc(hwnd, id, wp, lp);
                if let Some((work, _, _)) = taskbar_work_area(monitor) {
                    (*params).rgrc[0] = work;
                }
                return result;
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
                if let Ok(host) = dispatch.host.try_borrow() {
                    let size = host.window.inner_size();
                    if !host.window.is_decorated()
                        && host.window.is_resizable()
                        && IsZoomed(hwnd) == 0
                        && host.window.fullscreen().is_none()
                    {
                        let dpi = host.dpi();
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
                    if host.status_caption_hit(point, size.into()) {
                        return HTCAPTION as isize;
                    }
                }
                return hit;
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

pub fn run(options: Options) -> Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event()
        .build()
        .context("create winit event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = Application {
        options: Some(options),
        state: None,
        proxy: event_loop.create_proxy(),
        error: None,
    };
    event_loop
        .run_app(&mut app)
        .context("run winit event loop")?;
    app.error.map_or(Ok(()), Err)
}

struct Application {
    options: Option<Options>,
    state: Option<Rc<WindowDispatch>>,
    proxy: EventLoopProxy<Wake>,
    error: Option<anyhow::Error>,
}

impl Application {
    fn dispatch(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        let Some(state) = &self.state else { return };
        state.enqueue(event);
        if state.error.borrow().is_some() || state.host.try_borrow().is_ok_and(|host| host.exit) {
            self.error = state.error.take();
            // Drop renderer and session before the Window destroys its HWND.
            self.state = None;
            event_loop.exit();
        }
        self.update_control_flow(event_loop);
    }

    fn update_control_flow(&self, event_loop: &ActiveEventLoop) {
        let deadline = self
            .state
            .as_ref()
            .and_then(|state| state.host.try_borrow().ok()?.next_deadline());
        event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

impl ApplicationHandler<Wake> for Application {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, _: StartCause) {
        self.dispatch(event_loop, WindowEvent::CheckDeadlines);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(options) = self.options.take() else {
            return;
        };
        match Host::create(event_loop, options, self.proxy.clone()) {
            Ok(state) => self.state = Some(state),
            Err(error) => {
                self.error = Some(error);
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        self.dispatch(event_loop, WindowEvent::Wake(event));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WinitEvent) {
        self.dispatch(event_loop, WindowEvent::Winit(event));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.dispatch(event_loop, WindowEvent::FlushKeyboard);
        self.dispatch(event_loop, WindowEvent::CheckDeadlines);
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.state = None;
    }
}

impl Host {
    fn sync_taskbar_order(&mut self) {
        const STACK_ONLY: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        unsafe {
            let foreground = GetForegroundWindow();
            let taskbar = if self.focused
                && foreground == self.hwnd
                && IsZoomed(self.hwnd) != 0
                && IsIconic(self.hwnd) == 0
                && self.window.fullscreen().is_none()
            {
                taskbar_work_area(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST))
                    .map(|(_, _, hwnd)| hwnd)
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
                // The auto-hide strip can receive input even when Explorer
                // still places the revealed taskbar behind this window.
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

    fn create(
        event_loop: &ActiveEventLoop,
        mut options: Options,
        proxy: EventLoopProxy<Wake>,
    ) -> Result<Rc<WindowDispatch>> {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("laztty")
                        .with_class_name("LazttyWindow")
                        .with_visible(false)
                        .with_decorations(!options.resize_only)
                        .with_theme(Some(Theme::Dark))
                        .with_cursor(CursorIcon::Text)
                        .with_drag_and_drop(false)
                        .with_transparent(true),
                )
                .context("create winit window")?,
        );
        let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
            anyhow::bail!("winit did not create a Win32 window");
        };
        let hwnd = handle.hwnd.get() as HWND;
        window.set_ime_allowed(true);
        options.apply_backdrop(Background::Opaque, |enable| set_acrylic(hwnd, enable))?;
        let dpi = (window.scale_factor() * 96.).round() as u32;
        // The owned Window outlives the renderer, including initialization failures.
        let mut renderer = unsafe {
            Renderer::new(
                hwnd as isize,
                dpi,
                options.opacity,
                options.font.as_deref(),
                options.font_size,
            )?
        };
        renderer.set_synthetic_bold(options.synthetic_bold);
        renderer.show_status_line(options.show_status_line);
        let (cw, _) = renderer.cell_size();
        let (cols, rows) = options.initial_grid;
        let _ = window.request_inner_size(PhysicalSize::new(
            cw * u32::from(cols),
            renderer.initial_client_height(rows),
        ));
        let (w, h) = window.inner_size().into();
        renderer.resize(w, h, dpi)?;
        let (cols, rows) = grid_for_client(
            w,
            h.saturating_sub(renderer.reserved_height()),
            renderer.cell_size(),
        );
        let notifications = Arc::new(TerminalNotifications {
            clipboard_owner: ClipboardOwner::start().map(Arc::new),
            ..Default::default()
        });
        let (session, forms) = spawn_terminal(
            &options,
            options.command.clone(),
            &options.cwd,
            (cols, rows),
            renderer.cell_size(),
            proxy.clone(),
            notifications.clone(),
        )?;
        let session = Multiplexer::new(
            session,
            (cols, rows),
            options.cwd.clone(),
            options.command[0].clone(),
        );
        let form_listeners = forms
            .into_iter()
            .map(|listener| (session.active_id(), listener))
            .collect();
        let config = proxy.clone();
        let watcher = options
            .config_path
            .as_deref()
            .map(|path| {
                ConfigWatcher::new(path, &options.config_modules, move || {
                    let _ = config.send_event(Wake::ConfigChanged);
                })
            })
            .transpose()?;
        // Reread after arming to cover changes during startup registration.
        if watcher.is_some() {
            let _ = proxy.send_event(Wake::ConfigChanged);
        }
        let start_maximized = options.start_maximized;
        let mut host = Host {
            monitor: None,
            refresh_rate: DEFAULT_REFRESH_RATE,
            shortcuts: Rc::new(RefCell::new(ShortcutState::new(options.keys.clone()))),
            status_line: crate::status_line::StatusLine::new(
                &options.command[0],
                &options.cwd,
                options.status_line,
            ),
            file_drag: dropped_files::FileDrag::default(),
            hwnd,
            notifications,
            output_proxy: proxy.clone(),
            session,
            webview: None,
            cli_form: None,
            socket_webviews: SocketWebViews::default(),
            webview_order: Vec::new(),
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
            legacy_surrogate: None,
            pending_input: VecDeque::new(),
            held_kitty_keys: Default::default(),
            suppressed_char_scans: [false; 256],
            preedit: None,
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
            composing: false,
            command_palette: None,
            search: None,
            copy_mode: false,
            copy_exit_key: None,
            zoom_steps: 0,
            backdrop_override: None,
            dragging: false,
            split_drag: None,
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
            scroll_pending: false,
            app_button: None,
            options,
            config_error: None,
            exit: false,
            config_watcher: watcher,
            window: window.clone(),
        };
        host.update_refresh_rate(true);
        let dispatch = Rc::new(WindowDispatch {
            host: RefCell::new(host),
            pending: RefCell::default(),
            error: RefCell::default(),
            file_drop_target: RefCell::default(),
            proxy,
            window,
        });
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
                eprintln!("laztty: register OLE file drops: {error}");
                // SAFETY: The live window still handles the legacy WM_DROPFILES message.
                unsafe { DragAcceptFiles(hwnd, 1) };
            }
        }
        unsafe {
            if !dispatch.window.is_decorated() {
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
                let outer = dispatch.window.outer_size();
                let inner = dispatch.window.inner_size();
                let _ = dispatch.window.request_inner_size(PhysicalSize::new(
                    w + outer.width.saturating_sub(inner.width),
                    h + outer.height.saturating_sub(inner.height),
                ));
            }
        }
        dispatch.window.set_maximized(start_maximized);
        dispatch.window.set_visible(true);
        {
            let mut host = dispatch.host.borrow_mut();
            host.update_socket_panes();
            host.configure_webview();
        }
        dispatch.drain();
        Ok(dispatch)
    }
}

fn set_acrylic(hwnd: HWND, enabled: bool) -> Result<()> {
    let backdrop = if enabled {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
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

fn set_cursor(session: &TerminalSession, options: &Options) {
    let (shape, blink) = options.cursor_style.terminal();
    session.set_default_cursor(shape, blink);
    let colors = &options.palette;
    session.set_cursor_colors(colors.cursor_fg, colors.cursor_bg, colors.cursor_border);
}

fn spawn_terminal(
    options: &Options,
    command: Vec<String>,
    cwd: &std::path::Path,
    cells: (u16, u16),
    cell_size: (u32, u32),
    proxy: EventLoopProxy<Wake>,
    notifications: Arc<TerminalNotifications>,
) -> Result<(TerminalSession, Option<PaneForms>)> {
    let forms = PaneForms::start(proxy.clone())
        .map_err(|error| eprintln!("laztty: form IPC unavailable: {error:#}"))
        .ok();
    let child_env = forms.as_ref().map(PaneForms::child_env).unwrap_or_default();
    let env = PANE_IPC_ENV.map(|key| {
        let value = child_env
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str());
        (key, value)
    });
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
            notify: move |event| notifications.notify(&proxy, event),
            clipboard,
        },
    )
    .context("launch terminal process")?;
    session.set_default_colors(options.palette.foreground, options.palette.background);
    session.set_ansi_palette(options.palette.ansi);
    set_cursor(&session, options);
    Ok((session, forms))
}
fn grid_for_client(w: u32, h: u32, (cw, ch): (u32, u32)) -> (u16, u16) {
    (
        (w / cw).clamp(2, i16::MAX as u32) as u16,
        (h / ch).clamp(1, i16::MAX as u32) as u16,
    )
}

struct Host {
    monitor: Option<winit::monitor::MonitorHandle>,
    refresh_rate: u32,
    shortcuts: Rc<RefCell<ShortcutState>>,
    status_line: crate::status_line::StatusLine,
    file_drag: dropped_files::FileDrag,
    notifications: Arc<TerminalNotifications>,
    output_proxy: EventLoopProxy<Wake>,
    hwnd: HWND,
    session: Multiplexer,
    // The controller must close before the renderer and its composition target.
    webview: Option<PaneWebView>,
    cli_form: Option<CliForm>,
    socket_webviews: SocketWebViews,
    webview_order: Vec<WebViewTarget>,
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
    legacy_surrogate: Option<u16>,
    pending_input: VecDeque<keyboard::PendingInput>,
    held_kitty_keys: keyboard::HeldKeys,
    suppressed_char_scans: [bool; 256],
    preedit: Option<keyboard::Preedit>,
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
    composing: bool,
    command_palette: Option<CommandPalette>,
    search: Option<laztty_core::HistorySearch>,
    copy_mode: bool,
    copy_exit_key: Option<u16>,
    zoom_steps: i32,
    backdrop_override: Option<(Background, f32)>,
    dragging: bool,
    split_drag: Option<pointer::SplitDrag>,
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
    scroll_pending: bool,
    app_button: Option<MouseButton>,
    options: Options,
    config_error: Option<String>,
    exit: bool,
    config_watcher: Option<ConfigWatcher>,
    // Renderer is declared first so its composition surface drops before the HWND.
    window: Arc<Window>,
}

/// Windows may deliver another event synchronously inside a clipboard, IME
/// or sizing call. Queue owned scalar events while the host is borrowed.
enum WindowEvent {
    FlushKeyboard,
    CheckDeadlines,
    Message(u32, WPARAM, LPARAM),
    FilesDropped(POINT, Vec<std::path::PathBuf>),
    Winit(WinitEvent),
    Wake(Wake),
}

struct WindowDispatch {
    host: RefCell<Host>,
    pending: RefCell<VecDeque<WindowEvent>>,
    error: RefCell<Option<anyhow::Error>>,
    file_drop_target: RefCell<Option<dropped_files::Registration>>,
    proxy: EventLoopProxy<Wake>,
    window: Arc<Window>,
}

impl Drop for WindowDispatch {
    fn drop(&mut self) {
        drop(self.file_drop_target.get_mut().take());
        let host = self.host.get_mut();
        unsafe {
            RemoveWindowSubclass(host.hwnd, Some(window_proc), 0);
        }
        host.close_forms();
        host.session.for_each(TerminalSession::shutdown);
    }
}

impl WindowDispatch {
    fn deliver(&self, id: u32, wp: WPARAM, lp: LPARAM) {
        self.enqueue(WindowEvent::Message(id, wp, lp));
    }

    fn enqueue(&self, event: WindowEvent) {
        self.pending.borrow_mut().push_back(event);
        self.drain();
    }

    fn drain(&self) {
        let Ok(mut host) = self.host.try_borrow_mut() else {
            return;
        };
        loop {
            let Some(event) = self.pending.borrow_mut().pop_front() else {
                break;
            };
            if self.error.borrow().is_some() {
                break;
            }
            if let Err(error) = host.event(event) {
                self.fail(error);
                break;
            }
        }
        if host.exit {
            let _ = self.proxy.send_event(Wake::Exit);
        }
    }

    fn fail(&self, error: anyhow::Error) {
        self.error.replace(Some(error));
        let _ = self.proxy.send_event(Wake::Exit);
    }
}

impl Host {
    fn prepare_pane_switch(&mut self) -> Result<()> {
        self.restore_terminal_focus();
        self.cancel_pointer();
        if let Some(search) = self.search.take() {
            self.session.end_search(search);
        }
        if self.copy_mode {
            self.session.copy_command(laztty_core::CopyCommand::Close);
        }
        self.session.focus(false)
    }

    fn finish_pane_switch(&mut self) -> Result<()> {
        self.search = None;
        self.search_deadline = None;
        self.image_deadline = None;
        self.copy_mode = false;
        self.copy_exit_key = None;
        self.preedit = None;
        self.composing = false;
        self.hover_cell = None;
        self.hover_pane = None;
        self.pressed_link = None;
        self.link_cursor = false;
        self.wheel_remainder = 0.;
        self.blink.stop();
        self.shortcuts.borrow_mut().leader_deadline = None;
        self.status_line = crate::status_line::StatusLine::new(
            self.session.active_program(),
            &self.session.active_directory(),
            self.options.status_line,
        );
        let rect = self.session.active_rect();
        self.cells = (rect.w.max(2), rect.h.max(1));
        self.session.focus(self.focused)?;
        self.window.set_cursor(CursorIcon::Text);
        self.update_socket_panes();
        self.place_webview((self.size.0, self.size.1));
        self.invalidate();
        Ok(())
    }

    fn activate_pane(&mut self, id: PaneId) -> Result<()> {
        if id != self.session.active_id() && self.session.session(id).is_some() {
            self.prepare_pane_switch()?;
            self.session.activate(id);
            self.finish_pane_switch()?;
        }
        Ok(())
    }

    fn activate_tab(&mut self, index: usize) -> Result<()> {
        if index < self.session.tab_count() && index != self.session.active_tab() {
            self.prepare_pane_switch()?;
            self.session.activate_tab(index);
            self.finish_pane_switch()?;
        }
        Ok(())
    }

    fn relayout_sessions(&mut self) -> Result<()> {
        self.renderer
            .show_status_line(self.options.show_status_line || self.session.tab_count() > 1);
        self.resize(true)
    }

    fn open_session(
        &mut self,
        entry: Option<&crate::config::LaunchCommand>,
        direction: Option<crate::config::Direction>,
    ) -> Result<()> {
        let cells = if let Some(direction) = direction {
            let Some(size) = self.session.split_size(direction) else {
                return Ok(());
            };
            size
        } else {
            self.grid_cells
        };
        let base = self.session.active_directory();
        let cwd = entry
            .and_then(|item| item.cwd.as_ref())
            .map_or(base.clone(), |path| base.join(path));
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let command = entry.map_or_else(
            || self.options.default_command.clone(),
            |item| item.args.clone(),
        );
        let program = command.first().context("missing shell executable")?.clone();
        let (session, forms) = spawn_terminal(
            &self.options,
            command,
            &cwd,
            cells,
            self.renderer.cell_size(),
            self.output_proxy.clone(),
            self.notifications.clone(),
        )?;
        session.set_output_refresh_rate(self.refresh_rate);
        self.prepare_pane_switch()?;
        if let Some(direction) = direction {
            self.session.split(session, cwd, program, direction);
        } else {
            self.session.add_tab(session, cwd, program);
        }
        if let Some(listener) = forms {
            self.form_listeners
                .insert(self.session.active_id(), listener);
        }
        self.relayout_sessions()?;
        self.finish_pane_switch()
    }

    fn close_active_pane(&mut self) -> Result<()> {
        self.prepare_pane_switch()?;
        let active = self.session.active_id();
        self.renderer.forget_pane_images(active);
        let remaining = self.session.remove(active);
        self.prune_form_panes();
        if !remaining {
            self.exit = true;
            return Ok(());
        }
        self.relayout_sessions()?;
        self.finish_pane_switch()
    }

    fn close_active_tab(&mut self) -> Result<()> {
        self.prepare_pane_switch()?;
        for id in self.session.active_tab_panes() {
            self.renderer.forget_pane_images(id);
            if !self.session.remove(id) {
                self.prune_form_panes();
                self.exit = true;
                return Ok(());
            }
        }
        self.prune_form_panes();
        self.relayout_sessions()?;
        self.finish_pane_switch()
    }

    fn retire_exited(&mut self) -> Result<()> {
        let active = self.session.active_id();
        let tabs = self.session.tab_count();
        let panes = self.session.pane_count();
        let closed = self
            .session
            .reap_exited(|id| self.renderer.forget_pane_images(id));
        self.notifications.apply_clipboard(self.hwnd);
        if closed {
            self.prune_form_panes();
            self.exit = true;
        } else if tabs != self.session.tab_count() || panes != self.session.pane_count() {
            let active_changed = active != self.session.active_id();
            if active_changed {
                self.restore_terminal_focus();
            }
            self.prune_form_panes();
            self.cancel_pointer();
            self.relayout_sessions()?;
            if active_changed {
                self.finish_pane_switch()?;
            }
        }
        Ok(())
    }

    fn status_caption_hit(&self, point: POINT, client: (u32, u32)) -> bool {
        // The tab labels need client input. The rest of the footer can drag the window.
        self.status_line_visible()
            && self.window.fullscreen().is_none()
            && !self.dragging
            && self.app_button.is_none()
            && self.split_drag.is_none()
            && (point.x < 0
                || self
                    .status_line
                    .tab_at((point.x as u32 / self.renderer.cell_size().0) as u16)
                    .is_none())
            && status_line_contains(point, client, self.renderer.cell_size().1)
    }

    fn event(&mut self, event: WindowEvent) -> Result<()> {
        // Native move/resize loops can dispatch events without returning to
        // about_to_wait. Service elapsed work on those events as well.
        self.run_due_timers(Instant::now());
        match event {
            WindowEvent::CheckDeadlines => (),
            WindowEvent::FilesDropped(point, paths) => {
                self.wheel_animation = None;
                self.finish_file_drop(point, &paths)?;
            }
            WindowEvent::FlushKeyboard => self.flush_keyboard(true)?,
            WindowEvent::Wake(Wake::PointerCancelled) => {
                // ReleaseCapture precedes winit's public button-up event. A new
                // gesture may already have captured again before this wake.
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
            WindowEvent::Winit(WinitEvent::Focused(focused)) => {
                self.focused = focused;
                self.taskbar_order_pending = focused;
                if !focused && self.stacked_under_taskbar.is_some() {
                    self.sync_taskbar_order();
                }
                if !focused {
                    self.flush_keyboard(true)?;
                    self.release_kitty_keys()?;
                    self.shortcuts.borrow_mut().leader_deadline = None;
                    self.modifiers = Modifiers::default();
                    self.super_pressed = false;
                    self.cancel_pointer();
                    self.composing = false;
                    self.preedit = None;
                    self.suppressed_char_scans.fill(false);
                }
                self.blink.stop();
                self.invalidate();
                self.session.focus(focused)?;
                self.legacy_surrogate = None;
            }
            WindowEvent::Winit(WinitEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            }) => {
                if !is_synthetic && event.state == winit::event::ElementState::Pressed {
                    self.wheel_animation = None;
                }
                self.keyboard(event, is_synthetic)?;
            }
            WindowEvent::Winit(WinitEvent::Ime(event)) => {
                self.wheel_animation = None;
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
                if self.composing {
                    self.invalidate();
                }
            }
            WindowEvent::Message(id, wp, lp) => {
                self.wheel_animation = None;
                self.native_keyboard(id, wp, lp)?;
            }
            WindowEvent::Winit(_) => (),
        }
        Ok(())
    }

    fn next_deadline(&self) -> Option<Instant> {
        [
            self.config_deadline,
            self.web_assets_deadline,
            self.form_anchor_deadline(),
            self.search_deadline,
            self.image_deadline,
            self.drag_deadline,
            self.blink.next_deadline(),
            self.wheel_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn run_due_timers(&mut self, now: Instant) {
        if take_due(&mut self.config_deadline, now) {
            self.reload(false);
        }
        if take_due(&mut self.web_assets_deadline, now) {
            self.reload_webview();
        }
        if self
            .form_anchor_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            self.advance_form_anchor(now);
        }
        let search_due = take_due(&mut self.search_deadline, now);
        let image_due = take_due(&mut self.image_deadline, now);
        let wheel_due = self.wheel_due(now);
        let blink_changed = self.blink.tick(now);
        if search_due || image_due || wheel_due || blink_changed {
            self.invalidate();
        }
        if take_due(&mut self.drag_deadline, now) && self.dragging && self.drag_scroll != 0 {
            self.session.scroll(self.drag_scroll);
            self.extend_drag();
            self.drag_deadline = Some(now + DRAG_INTERVAL);
        }
    }

    fn invalidate(&self) {
        self.window.request_redraw();
    }

    fn frame_interval(&self) -> Duration {
        Duration::from_secs_f64(1. / f64::from(self.refresh_rate))
    }

    fn dpi(&self) -> u32 {
        (self.window.scale_factor() * 96.).round() as u32
    }

    fn update_refresh_rate(&mut self, force: bool) {
        let monitor = self.window.current_monitor();
        if !force && self.monitor == monitor {
            return;
        }
        let hz = monitor
            .as_ref()
            .and_then(|m| m.refresh_rate_millihertz())
            .map(|mhz| mhz.div_ceil(1000))
            .filter(|&hz| hz != 0)
            .unwrap_or(DEFAULT_REFRESH_RATE);
        self.monitor = monitor;
        self.refresh_rate = hz;
        self.session
            .for_each(|session| session.set_output_refresh_rate(hz));
    }

    fn reload(&mut self, force: bool) {
        if let Some(watcher) = &mut self.config_watcher
            && let Err(error) = watcher.refresh(&self.options.config_modules)
        {
            eprintln!("laztty: {error:#}");
        }
        if self.options.config_path.is_none() {
            return;
        }
        if !force && self.config_error.is_none() && self.options.config_is_unchanged() {
            return;
        }
        let result = self.apply_config(force);
        if result.is_ok()
            && let Some(watcher) = &mut self.config_watcher
        {
            if let Err(error) = watcher.refresh(&self.options.config_modules) {
                eprintln!("laztty: {error:#}");
            } else if !self.options.config_is_unchanged() {
                self.config_deadline = Some(Instant::now() + CONFIG_DELAY);
            }
        }
        self.config_error = result.err().map(|error| {
            eprintln!("laztty: {error:#}");
            format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " ")
        });
        self.invalidate();
    }

    fn apply_config(&mut self, force: bool) -> Result<()> {
        let mut new =
            Options::load(std::env::args().skip(1), false)?.context("missing configuration")?;
        if self.options.config_text.is_some() && new.config_text.is_none() {
            anyhow::bail!("configuration file disappeared");
        }
        let previous = self.backdrop().0;
        new.apply_backdrop(previous, |enable| set_acrylic(self.hwnd, enable))?;
        let old_acrylic = previous == Background::Acrylic;
        let acrylic = new.background == Background::Acrylic;
        let dpi = self.dpi();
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
        self.renderer
            .show_status_line(new.show_status_line || self.session.tab_count() > 1);
        self.resize(true)?;
        if new.palette != self.options.palette {
            self.session.for_each(|session| {
                session.set_default_colors(new.palette.foreground, new.palette.background);
                session.set_ansi_palette(new.palette.ansi);
            });
        }
        self.session.for_each(|session| set_cursor(session, &new));
        self.zoom_steps = zoom_steps;
        self.backdrop_override = None;
        self.renderer.set_synthetic_bold(new.synthetic_bold);
        self.status_line.set_options(new.status_line);
        let webview_changed = self.options.webview != new.webview;
        self.options = new;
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
        let dpi = self.dpi();
        self.update_socket_panes();
        if self.window.is_minimized() == Some(true) {
            self.blink.stop();
            self.image_deadline = None;
            self.wheel_animation = None;
            self.place_webview((0, 0));
            return Ok(());
        }
        let geometry_changed = (w, h, dpi) != self.size;
        if geometry_changed || refit {
            self.wheel_animation = None;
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
        let cells = grid_for_client(
            w,
            h.saturating_sub(self.renderer.reserved_height()),
            cell_size,
        );
        self.grid_cells = cells;
        self.session
            .for_each(|session| session.set_cell_size(cell_size.0, cell_size.1));
        self.session.resize_all(cells)?;
        let rect = self.session.active_rect();
        self.cells = (rect.w.max(2), rect.h.max(1));
        if self.hover_cell.is_some() {
            self.refresh_hover_position();
        }
        self.place_webview((w, h));
        self.invalidate();
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        if self.window.is_minimized() == Some(true) {
            self.image_deadline = None;
            self.wheel_animation = None;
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
            self.session
                .snapshot_at_pointer_with_overscan(col, row, overscan)
        } else {
            (self.session.frame_with_overscan(overscan), false)
        };
        if let Some(id) = self.hover_pane.filter(|id| *id != self.session.active_id())
            && let Some((col, row)) = self.hover_cell
            && let Some(session) = self.session.session(id)
            && !self.dragging
            && self.app_button.is_none()
        {
            link_cursor =
                !session.modes().mouse_reporting && session.link_target_at(col, row).is_some();
        }
        let tabs = self.session.tab_labels();
        if self.link_cursor != link_cursor {
            self.link_cursor = link_cursor;
            self.window.set_cursor(if link_cursor {
                CursorIcon::Pointer
            } else {
                CursorIcon::Text
            });
        }
        if let Some(cells) = self.renderer.status_cells() {
            let mode = if self.search.is_some() {
                "SEARCH"
            } else if self.copy_mode {
                "COPY"
            } else if self
                .command_palette
                .as_ref()
                .is_some_and(|p| !p.is_launcher())
            {
                "PALETTE"
            } else {
                "NORMAL"
            };
            self.status_line
                .update(cells, &self.session, &frame, mode, self.grid_cells.0, &tabs);
        }
        let program_status = tabs
            .iter()
            .find(|tab| tab.active)
            .and_then(|tab| tab.program_status.as_deref());
        if let Some(title) = self.title.update(&frame.title, program_status) {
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
        if let Some(preedit) = &self.preedit {
            let color = self
                .options
                .palette
                .compose_cursor
                .unwrap_or(frame.cursor_bg);
            frame.show_preedit_clause(&preedit.text, preedit.caret, preedit.target.clone(), color);
        }
        let (composed, webview_cells) = self.compose_panes(frame);
        self.place_webview_in_cells((self.size.0, self.size.1), webview_cells);
        self.renderer.set_pane_focus(composed.focus);
        let mut frame = composed.frame;
        let inactive_cursors = composed.inactive_cursors;
        let mut scrolled = composed.scrolled;
        let active_scroll = scrolled
            .iter()
            .find(|pane| pane.active)
            .map_or(0, |pane| pane.offset);
        if let Some((col, row)) = frame.input_position {
            let cells = self.renderer.cell_size();
            let (x, y) = self
                .renderer
                .grid_placement()
                .cell_pixel((col.into(), row.into()), cells);
            self.window.set_ime_cursor_area(
                PhysicalPosition::new(x as u32, y as u32 + active_scroll),
                PhysicalSize::<u32>::from(cells),
            );
        }
        if let Some(message) = self.config_error.as_ref().or(self.webview_error.as_ref()) {
            let start = frame.cells.len().saturating_sub(usize::from(frame.cols));
            for (cell, c) in frame.cells[start..]
                .iter_mut()
                .zip(message.chars().chain(std::iter::repeat(' ')))
            {
                cell.text.clear();
                cell.text.push(c);
                cell.fg = laztty_core::Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                };
                cell.bg = laztty_core::Rgb {
                    r: 115,
                    g: 37,
                    b: 46,
                };
                cell.default_background = false;
                cell.wide_spacer = false;
            }
        }
        let cursor_frame = scrolled
            .iter_mut()
            .find(|pane| pane.active)
            .map_or(&mut frame, |pane| &mut pane.frame);
        let blink_position = cursor_frame
            .cursor
            .filter(|c| {
                self.focused && c.blinking && !self.composing && self.options.blink_rate > 0
            })
            .map(|c| (c.col, c.row));
        self.blink.sync(
            Instant::now(),
            blink_position,
            if blink_position.is_some() {
                self.options.blink_rate
            } else {
                0
            },
        );
        if !self.blink.visible {
            cursor_frame.cursor = None;
        }
        if self.composing
            && let Some(color) = self.options.palette.compose_cursor
        {
            cursor_frame.cursor_bg = color;
            cursor_frame.cursor_border = color;
        }
        let presented = self.renderer.paint_with_scroll_and_images(
            &frame,
            self.focused,
            &inactive_cursors,
            &scrolled,
            &composed.images.placements,
        )?;
        if presented {
            self.scroll_pending = false;
        }
        let now = Instant::now();
        let interval = self.frame_interval();
        self.finish_wheel_frame(presented, now);
        self.image_deadline = composed
            .images
            .next_frame
            .map(|deadline| deadline.max(now + interval));
        self.apply_socket_focus();
        Ok(())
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
        let base = self.options.font_size;
        let step = delta.map_or(0, |change| self.zoom_steps.saturating_add(change));
        let (step, next) = scaled_font_size(base, step, self.options.font_zoom_factor);
        if step == self.zoom_steps {
            return Ok(());
        }
        let dpi = self.dpi();
        let opacity = self.backdrop().1;
        self.renderer
            .reconfigure(dpi, opacity, self.options.font.as_deref(), next)?;
        self.zoom_steps = step;
        self.resize(true)
    }

    fn toggle_backdrop(&mut self) -> Result<()> {
        let was_acrylic = self.backdrop().0 == Background::Acrylic;
        let next = if was_acrylic {
            (
                Background::Transparent,
                self.options.backdrop_toggle_opacity,
            )
        } else {
            (Background::Acrylic, 0.)
        };
        set_acrylic(self.hwnd, !was_acrylic)?;
        let dpi = self.dpi();
        if let Err(error) = self.renderer.reconfigure(
            dpi,
            next.1,
            self.options.font.as_deref(),
            scaled_font_size(
                self.options.font_size,
                self.zoom_steps,
                self.options.font_zoom_factor,
            )
            .1,
        ) {
            let _ = set_acrylic(self.hwnd, was_acrylic);
            return Err(error.into());
        }
        self.backdrop_override = Some(next);
        self.invalidate();
        Ok(())
    }

    fn cell_under_pointer(&self, pt: POINT) -> Option<(u16, i32)> {
        let (pane, cell) = self.pane_at_pointer(pt)?;
        (pane.id == self.session.active_id()).then_some(cell)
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
        let pane = self.pane_grid(self.session.active_rect());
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

    fn spawn_window(&self, entry: Option<&crate::config::LaunchCommand>) -> Result<()> {
        let base = self.session.active_directory();
        let cwd = entry
            .and_then(|item| item.cwd.as_ref())
            .map_or_else(|| base.clone(), |path| base.join(path));
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let mut child = std::process::Command::new(std::env::current_exe()?);
        child.args(&self.options.window_args).arg("--cwd").arg(cwd);
        for key in PANE_IPC_ENV {
            child.env_remove(key);
        }
        if let Some(item) = entry {
            child.arg("--").args(&item.args);
        }
        child.spawn().context("start new terminal window")?;
        Ok(())
    }

    fn perform(&mut self, action: Action) -> Result<()> {
        self.wheel_animation = None;
        match action {
            Action::SpawnTab | Action::SpawnCommandInNewTab(_) => {
                let entry = match &action {
                    Action::SpawnCommandInNewTab(entry) => Some(entry),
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
                if let Some(id) = self.session.neighbor(direction) {
                    self.activate_pane(id)?;
                }
            }
            Action::AdjustPaneSize(direction, amount) => {
                if self
                    .session
                    .adjust_active_split(direction, i32::from(amount))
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
                    unsafe {
                        PostMessageW(self.hwnd, CONFIRM_CLOSE, 1, 0);
                    }
                } else {
                    self.close_active_tab()?;
                }
            }
            Action::ActivateCopyMode => {
                if !self.dragging && self.app_button.is_none() {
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
            Action::SpawnWindow | Action::SpawnCommandInNewWindow(_) => {
                let command = match &action {
                    Action::SpawnCommandInNewWindow(command) => Some(command),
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
            Action::ScrollByPage(pages) => {
                self.session
                    .scroll(-i32::from(pages) * i32::from(self.cells.1));
            }
            Action::ReloadConfiguration => self.reload(true),
            Action::CloseCurrentPane(confirm) => {
                if confirm {
                    unsafe {
                        PostMessageW(self.hwnd, CONFIRM_CLOSE, 0, 0);
                    }
                } else {
                    self.close_active_pane()?;
                }
            }
            Action::MinimizeWindow => self.window.set_minimized(true),
            Action::ToggleMaximizeWindow => {
                self.window.set_fullscreen(None);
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
                self.window.set_fullscreen(fullscreen);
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
            Action::DisableDefaultAssignment => (),
        }
        Ok(())
    }
}

fn open_web_link(hwnd: HWND, url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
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

fn scaled_font_size(base: f32, step: i32, factor: f64) -> (i32, f32) {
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

fn status_line_contains(point: POINT, (width, height): (u32, u32), row_height: u32) -> bool {
    let (Ok(x), Ok(y)) = (u32::try_from(point.x), u32::try_from(point.y)) else {
        return false;
    };
    x < width && y < height && y >= height.saturating_sub(row_height)
}

fn is_window_drag_chord(mods: Modifiers, win: bool) -> bool {
    !mods.alt && ((mods.ctrl && mods.shift && !win) || (!mods.ctrl && !mods.shift && win))
}
