use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::{from_ref, null, null_mut};
use std::time::Instant;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
#[cfg(test)]
mod chrome_tests;
#[cfg(test)]
mod clipboard_test;
mod copy_mode;
mod dropped_files;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::options::{Background, Options};
use crate::palette::CommandPalette;
use crate::{config::Action, watch::ConfigWatcher};
use crate::{
    fullscreen::Fullscreen,
    input_state::{BLINK_TIMER, Blink, Clicks},
};
use anyhow::{Context, Result, ensure};
use laztty_core::{Key, Modifiers, MouseButton, MouseEvent, SelectionKind, TerminalSession};
use laztty_render::Renderer;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
    UI::{HiDpi::*, Input::Ime::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const OUTPUT: u32 = WM_APP + 1;
const DRAW: u32 = WM_APP + 2;
const RESIZE: u32 = WM_APP + 3;
const FOCUS: u32 = WM_APP + 4;
const CONFIG_CHANGED: u32 = WM_APP + 5;
const CONFIG_TIMER: usize = 0x1a27;
const DRAG_TIMER: usize = 0x1a29;
const SEARCH_TIMER: usize = 0x1a2a;
const COMPOSING: u32 = WM_APP + 6;
const CONFIRM_CLOSE: u32 = WM_APP + 7;
const UNICODE_TEXT: u32 = 13; // CF_UNICODETEXT

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe fn ime_string(imc: HIMC, kind: IME_COMPOSITION_STRING) -> Vec<u16> {
    unsafe {
        let bytes = ImmGetCompositionStringW(imc, kind, null_mut(), 0);
        if bytes <= 0 {
            return Vec::new();
        }
        let mut units = vec![0u16; bytes as usize / 2];
        let read = ImmGetCompositionStringW(
            imc,
            kind,
            units.as_mut_ptr().cast(),
            (units.len() * 2) as u32,
        );
        units.truncate(read.max(0) as usize / 2);
        units
    }
}

unsafe fn ime_target_clause(imc: HIMC, units: usize) -> Option<std::ops::Range<usize>> {
    let mut attrs = vec![0u8; units];
    let count = unsafe {
        ImmGetCompositionStringW(imc, GCS_COMPATTR, attrs.as_mut_ptr().cast(), units as u32)
    };
    if count <= 0 || count as usize != units {
        return None;
    }
    let target = |attr: &u8| {
        matches!(
            u32::from(attr & 0xf),
            ATTR_TARGET_CONVERTED | ATTR_TARGET_NOTCONVERTED
        )
    };
    let start = attrs.iter().position(target)?;
    let len = attrs[start..]
        .iter()
        .take_while(|attr| target(attr))
        .count();
    (len != units).then_some(start..start + len)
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

unsafe extern "system" fn window_proc(hwnd: HWND, id: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        // Windows takes over message dispatch during an interactive move/size
        // or system menu. Messages delivered here must also reach the pane.
        let deliver = |event| {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowDispatch;
            if let Some(dispatch) = state.as_ref() {
                dispatch.deliver(event, wp, lp);
            }
        };
        match id {
            WM_DROPFILES => {
                let paths = dropped_files::take_paths(wp as _);
                let dispatch = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowDispatch;
                if let Some(dispatch) = dispatch.as_ref().filter(|_| !paths.is_empty()) {
                    dispatch.enqueue(WindowEvent::FilesDropped(paths));
                }
            }
            WM_PAINT => {
                let mut paint = std::mem::zeroed();
                BeginPaint(hwnd, &mut paint);
                EndPaint(hwnd, &paint);
                deliver(DRAW);
            }
            WM_ERASEBKGND => return 1,
            WM_NCCALCSIZE if restored_resize_frame(hwnd) => {
                // The first RECT is the proposed window rectangle for both
                // NCCALCSIZE_PARAMS (wp != 0) and the single-RECT form.
                let rect = lp as *mut RECT;
                let top = (*rect).top;
                DefWindowProcW(hwnd, id, wp, lp);
                (*rect).top = top;
                return 0;
            }
            WM_NCHITTEST => {
                let hit = DefWindowProcW(hwnd, id, wp, lp);
                if hit != HTCLIENT as isize {
                    return hit;
                }
                let mut rect: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rect);
                let mut point = POINT {
                    x: lp as i16 as i32,
                    y: (lp >> 16) as i16 as i32,
                };
                ScreenToClient(hwnd, &mut point);
                if restored_resize_frame(hwnd) {
                    let dpi = GetDpiForWindow(hwnd);
                    let top = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi);
                    if (0..top).contains(&point.y) {
                        let side = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                        return if point.x <= side {
                            HTTOPLEFT
                        } else if point.x >= rect.right - side {
                            HTTOPRIGHT
                        } else {
                            HTTOP
                        } as isize;
                    }
                }
                let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowDispatch;
                if state.as_ref().is_some_and(|dispatch| {
                    dispatch.host.try_borrow().is_ok_and(|host| {
                        host.status_caption_hit(point, (rect.right as u32, rect.bottom as u32))
                    })
                }) {
                    // Let Windows handle moving, snapping, and restoring a maximized window.
                    return HTCAPTION as isize;
                }
                return hit;
            }
            WM_LBUTTONDOWN
                if window_drag_modifiers(wp)
                    && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME != 0 =>
            {
                let mut point = POINT {
                    x: lp as i16 as i32,
                    y: (lp >> 16) as i16 as i32,
                };
                ClientToScreen(hwnd, &mut point);
                let pos = (point.y as u16 as isize) << 16 | point.x as u16 as isize;
                return DefWindowProcW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, pos);
            }
            WM_SETCURSOR if lp as u16 == HTCLIENT as u16 => {
                let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowDispatch;
                if state
                    .as_ref()
                    .is_some_and(|d| d.host.try_borrow().is_ok_and(|h| h.link_cursor))
                {
                    SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                    return 1;
                }
                return DefWindowProcW(hwnd, id, wp, lp);
            }
            WM_SIZE => {
                PostMessageW(hwnd, RESIZE, 0, 0);
            }
            WM_MOVE | WM_DISPLAYCHANGE => {
                deliver(id);
                return DefWindowProcW(hwnd, id, wp, lp);
            }
            WM_DPICHANGED => {
                let rect = &*(lp as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                PostMessageW(hwnd, RESIZE, 0, 0);
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                PostMessageW(hwnd, FOCUS, usize::from(id == WM_SETFOCUS), 0);
            }
            WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
                PostMessageW(
                    hwnd,
                    COMPOSING,
                    usize::from(id == WM_IME_STARTCOMPOSITION),
                    0,
                );
            }
            WM_IME_SETCONTEXT => {
                return DefWindowProcW(hwnd, id, wp, lp & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
            }
            WM_IME_COMPOSITION => {
                if lp as u32 & GCS_RESULTSTR != 0 {
                    let imc = ImmGetContext(hwnd);
                    if !imc.is_null() {
                        for unit in ime_string(imc, GCS_RESULTSTR) {
                            PostMessageW(hwnd, WM_CHAR, usize::from(unit), 1);
                        }
                        ImmReleaseContext(hwnd, imc);
                    }
                }
                PostMessageW(hwnd, DRAW, 0, 0);
            }
            WM_UNICHAR if wp == 0xffff => return 1,
            WM_CHAR | WM_SYSCHAR | WM_UNICHAR | WM_MOUSEWHEEL | WM_LBUTTONDOWN | WM_LBUTTONUP
            | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEMOVE
            | WM_MOUSELEAVE | WM_CAPTURECHANGED | OUTPUT | DRAW | RESIZE | FOCUS
            | CONFIG_CHANGED | COMPOSING => deliver(id),
            WM_TIMER if matches!(wp, BLINK_TIMER | CONFIG_TIMER | DRAG_TIMER | SEARCH_TIMER) => {
                deliver(id)
            }
            CONFIRM_CLOSE if IsWindowEnabled(hwnd) != 0 => {
                if MessageBoxW(
                    hwnd,
                    wide("Close this terminal?").as_ptr(),
                    wide("laztty").as_ptr(),
                    MB_YESNO | MB_ICONQUESTION,
                ) == IDYES
                {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return DefWindowProcW(hwnd, id, wp, lp);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, id, wp, lp),
        }
        0
    }
}

pub fn run(mut options: Options) -> Result<()> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let name = wide("LazttyWindow");
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_IBEAM),
            ..std::mem::zeroed()
        };
        ensure!(
            RegisterClassW(&class) != 0,
            "register window: {}",
            std::io::Error::last_os_error()
        );
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            name.as_ptr(),
            wide("laztty").as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            600,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        ensure!(
            !hwnd.is_null(),
            "create window: {}",
            std::io::Error::last_os_error()
        );
        let style = if options.resize_only {
            let style = window_style(true);
            SetWindowLongW(hwnd, GWL_STYLE, style as i32);
            style
        } else {
            WS_OVERLAPPEDWINDOW
        };
        let dark = 1i32;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            4,
        );
        options.apply_backdrop(Background::Opaque, |enable| set_acrylic(hwnd, enable))?;
        let dpi = GetDpiForWindow(hwnd);
        let mut renderer = Renderer::new(
            hwnd as isize,
            dpi,
            options.opacity,
            options.font.as_deref(),
            options.font_size,
        )?;
        renderer.set_synthetic_bold(options.synthetic_bold);
        renderer.show_status_line(options.show_status_line);
        let (cw, _) = renderer.cell_size();
        let (cols, rows) = options.initial_grid;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: (cw * u32::from(cols)) as i32,
            bottom: renderer.initial_client_height(rows) as i32,
        };
        if AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi) == 0 {
            return Err(std::io::Error::last_os_error()).context("calculate initial window bounds");
        }
        if options.resize_only {
            rect.top = 0;
        }
        if SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        ) == 0
        {
            return Err(std::io::Error::last_os_error()).context("set initial window size");
        }
        let (w, h) = client_size(hwnd);
        renderer.resize(w, h, dpi)?;
        let (cols, rows) = grid_for_client(
            w,
            h.saturating_sub(renderer.reserved_height()),
            renderer.cell_size(),
        );
        let queued = Arc::new(AtomicBool::new(false));
        let wake = queued.clone();
        let handle = hwnd as isize;
        let session = TerminalSession::spawn_in(
            options.command.clone(),
            cols,
            rows,
            options.color_output,
            &options.cwd,
            move || {
                if !wake.swap(true, Ordering::AcqRel) {
                    PostMessageW(handle as HWND, OUTPUT, 0, 0);
                }
            },
        )
        .context("launch terminal process")?;
        session.set_default_colors(options.palette.foreground, options.palette.background);
        session.set_ansi_palette(options.palette.ansi);
        set_cursor(&session, &options);
        let _watcher = options
            .config_path
            .as_deref()
            .map(|path| {
                ConfigWatcher::new(path, move || {
                    PostMessageW(handle as HWND, CONFIG_CHANGED, 0, 0);
                })
            })
            .transpose()?;
        let start_maximized = options.start_maximized;
        let mut host = Host {
            monitor: null_mut(),
            leader_deadline: None,
            status_line: crate::status_line::StatusLine::new(&options.command[0], &options.cwd),
            shell_quoting: dropped_files::Quoting::for_program(&options.command[0]),
            hwnd,
            queued,
            session,
            renderer,
            size: (w, h, dpi),
            cells: (cols, rows),
            title: String::new(),
            surrogate: None,
            clicks: Clicks::default(),
            drag_point: POINT { x: 0, y: 0 },
            drag_scroll: 0,
            blink: Blink::default(),
            focused: false,
            composing: false,
            command_palette: None,
            search: None,
            copy_mode: false,
            copy_exit_key: None,
            fullscreen: None,
            zoom_steps: 0,
            backdrop_override: None,
            dragging: false,
            hover_cell: None,
            link_cursor: false,
            pressed_link: None,
            wheel_remainder: 0,
            app_button: None,
            options,
            config_error: None,
        };
        host.update_refresh_rate(true);
        let window = WindowDispatch {
            host: RefCell::new(host),
            pending: RefCell::default(),
            error: RefCell::default(),
        };
        // The stack binding stays in place until the HWND is destroyed below.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, from_ref(&window) as isize);
        windows_sys::Win32::UI::Shell::DragAcceptFiles(hwnd, 1);
        ShowWindow(
            hwnd,
            if start_maximized {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            },
        );
        let result = window.messages(hwnd);
        if IsWindow(hwnd) != 0 {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DestroyWindow(hwnd);
        }
        window.host.borrow_mut().session.shutdown();
        result
    }
}

fn window_style(resize_only: bool) -> u32 {
    if resize_only {
        // WS_BORDER includes the thin visible edge in the native resize frame.
        WS_POPUP | WS_BORDER | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
    } else {
        WS_OVERLAPPEDWINDOW
    }
}

fn restored_resize_frame(hwnd: HWND) -> bool {
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        style & WS_CAPTION != WS_CAPTION && style & WS_THICKFRAME != 0 && IsZoomed(hwnd) == 0
    }
}

fn set_acrylic(hwnd: HWND, enabled: bool) -> Result<()> {
    use windows_sys::Win32::UI::Controls::MARGINS;
    let margin = if enabled { -1 } else { 0 };
    let backdrop = if enabled {
        DWMSBT_TRANSIENTWINDOW
    } else {
        DWMSBT_NONE
    };
    let glass = MARGINS {
        cxLeftWidth: margin,
        cxRightWidth: margin,
        cyTopHeight: margin,
        cyBottomHeight: margin,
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
        let hr = DwmExtendFrameIntoClientArea(hwnd, &glass);
        ensure!(
            hr >= 0,
            "extend Acrylic into the terminal client area (DWM {hr:#x})"
        );
    }
    Ok(())
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    unsafe {
        let mut rect = std::mem::zeroed();
        GetClientRect(hwnd, &mut rect);
        (rect.right.max(0) as u32, rect.bottom.max(0) as u32)
    }
}

fn set_cursor(session: &TerminalSession, options: &Options) {
    let (shape, blink) = options.cursor_style.terminal();
    session.set_default_cursor(shape, blink);
    let colors = &options.palette;
    session.set_cursor_colors(colors.cursor_fg, colors.cursor_bg, colors.cursor_border);
}
fn grid_for_client(w: u32, h: u32, (cw, ch): (u32, u32)) -> (u16, u16) {
    (
        (w / cw).clamp(2, i16::MAX as u32) as u16,
        (h / ch).clamp(1, i16::MAX as u32) as u16,
    )
}

struct Host {
    monitor: HMONITOR,
    leader_deadline: Option<Instant>,
    status_line: crate::status_line::StatusLine,
    shell_quoting: dropped_files::Quoting,
    queued: Arc<AtomicBool>,
    hwnd: HWND,
    session: TerminalSession,
    renderer: Renderer,
    size: (u32, u32, u32),
    cells: (u16, u16),
    title: String,
    surrogate: Option<u16>,
    clicks: Clicks,
    drag_point: POINT,
    drag_scroll: i32,
    blink: Blink,
    focused: bool,
    composing: bool,
    command_palette: Option<CommandPalette>,
    search: Option<laztty_core::HistorySearch>,
    copy_mode: bool,
    copy_exit_key: Option<u16>,
    fullscreen: Option<Fullscreen>,
    zoom_steps: i32,
    backdrop_override: Option<(Background, f32)>,
    dragging: bool,
    hover_cell: Option<(u16, u16)>,
    link_cursor: bool,
    pressed_link: Option<String>,
    wheel_remainder: i32,
    app_button: Option<MouseButton>,
    options: Options,
    config_error: Option<String>,
}

/// Windows may deliver another event synchronously inside a clipboard, IME
/// or sizing call. Queue owned scalar events while the host is borrowed.
enum WindowEvent {
    Message(u32, WPARAM, LPARAM),
    FilesDropped(Vec<String>),
}

struct WindowDispatch {
    host: RefCell<Host>,
    pending: RefCell<VecDeque<WindowEvent>>,
    error: RefCell<Option<anyhow::Error>>,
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
            let result = match event {
                WindowEvent::Message(id, wp, lp) => host.event(id, wp, lp),
                WindowEvent::FilesDropped(paths) => host.drop_files(&paths),
            };
            if let Err(error) = result {
                self.error.replace(Some(error));
                unsafe { PostQuitMessage(1) };
                break;
            }
        }
    }

    fn messages(&self, hwnd: HWND) -> Result<()> {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            loop {
                let ret = GetMessageW(&mut msg, null_mut(), 0, 0);
                ensure!(
                    ret >= 0,
                    "read window message: {}",
                    std::io::Error::last_os_error()
                );
                if ret == 0 {
                    return self.error.take().map_or(Ok(()), Err);
                }
                if msg.hwnd == hwnd && matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    // Check shortcuts before TranslateMessage generates WM_CHAR.
                    let handled = self.host.borrow_mut().key(msg.wParam as u16, msg.lParam)?;
                    self.drain();
                    if handled {
                        continue;
                    }
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Host {
    fn status_caption_hit(&self, point: POINT, client: (u32, u32)) -> bool {
        // The status line currently contains readouts only. Actionable controls
        // must remain HTCLIENT if they are added to this row.
        self.options.show_status_line
            && self.fullscreen.is_none()
            && !self.dragging
            && self.app_button.is_none()
            && status_line_contains(point, client, self.renderer.cell_size().1)
    }

    fn drop_files(&mut self, paths: &[String]) -> Result<()> {
        if self.copy_mode {
            return Ok(());
        }
        if let Some(search) = &mut self.search {
            crate::search::append(search, &paths.join(" "));
        } else if let Some(palette) = &mut self.command_palette {
            palette.type_text(&paths.join(" "));
        } else {
            let quoting = if self.session.modes().alternate_screen {
                dropped_files::Quoting::Windows
            } else {
                self.shell_quoting
            };
            let text = dropped_files::arguments(paths, quoting);
            self.clear_selection();
            self.session.paste(&text)?;
        }
        self.invalidate();
        Ok(())
    }

    fn event(&mut self, id: u32, wp: WPARAM, lp: LPARAM) -> Result<()> {
        unsafe {
            match id {
                OUTPUT => {
                    self.queued.store(false, Ordering::Release);
                    if self.session.exited() {
                        DestroyWindow(self.hwnd);
                    } else if self.search.as_ref().is_some_and(|s| !s.query().is_empty()) {
                        // Coalesce live history rescans. The session holds its
                        // output notification until the next snapshot.
                        SetTimer(self.hwnd, SEARCH_TIMER, 100, None);
                    } else {
                        // WM_PAINT is delivered after keyboard and mouse input.
                        // A continuous stream of posted OUTPUT messages must
                        // not monopolize the UI thread with terminal redraws.
                        self.invalidate();
                    }
                }
                DRAW => {
                    ValidateRect(self.hwnd, null());
                    if self.session.exited() {
                        DestroyWindow(self.hwnd);
                    } else {
                        self.paint()?;
                    }
                }
                RESIZE => self.resize(false)?,
                WM_MOVE | WM_DISPLAYCHANGE => {
                    self.update_refresh_rate(id == WM_DISPLAYCHANGE);
                    if self.hover_cell.is_some() {
                        self.refresh_hover_position();
                        self.invalidate();
                    }
                    if self.composing {
                        // The Windows candidate popup follows screen coordinates,
                        // even when the input cell stays at the same client position.
                        self.invalidate();
                    }
                }
                CONFIG_CHANGED => {
                    SetTimer(self.hwnd, CONFIG_TIMER, 150, None);
                }
                WM_TIMER if wp == CONFIG_TIMER => {
                    KillTimer(self.hwnd, CONFIG_TIMER);
                    self.reload(false);
                }
                WM_TIMER if wp == SEARCH_TIMER => {
                    KillTimer(self.hwnd, SEARCH_TIMER);
                    self.invalidate();
                }
                FOCUS => {
                    self.focused = wp != 0;
                    if !self.focused {
                        self.leader_deadline = None;
                    }
                    self.blink.stop(self.hwnd);
                    self.invalidate();
                    self.session.focus(self.focused)?;
                    self.surrogate = None;
                }
                COMPOSING => {
                    self.composing = wp != 0;
                    self.invalidate();
                }
                WM_TIMER if wp == BLINK_TIMER => {
                    if self.blink.tick() {
                        self.invalidate();
                    }
                }
                WM_TIMER if wp == DRAG_TIMER => {
                    if self.dragging && self.drag_scroll != 0 {
                        self.session.scroll(self.drag_scroll);
                        self.extend_drag();
                    }
                }
                _ => self.input(id, wp, lp)?,
            }
            Ok(())
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn update_refresh_rate(&mut self, force: bool) {
        unsafe {
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            if !force && self.monitor == monitor {
                return;
            }
            self.monitor = monitor;
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let hz = if GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0
                && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
                    != 0
                && mode.dmDisplayFrequency > 1
            {
                mode.dmDisplayFrequency
            } else {
                60
            };
            self.session.set_output_refresh_rate(hz);
        }
    }

    fn reload(&mut self, force: bool) {
        let Some(path) = self.options.config_path.as_deref() else {
            return;
        };
        if !force && self.config_error.is_none() {
            match std::fs::read_to_string(path) {
                Ok(source) if self.options.config_text.as_ref() == Some(&source) => return,
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && self.options.config_text.is_none() =>
                {
                    return;
                }
                _ => (),
            }
        }
        let result = self.apply_config();
        self.config_error = result.err().map(|error| {
            eprintln!("laztty: {error:#}");
            format!("Config error: {}", error.root_cause()).replace(['\r', '\n'], " ")
        });
        self.invalidate();
    }

    fn apply_config(&mut self) -> Result<()> {
        let mut new =
            Options::load(std::env::args().skip(1), false)?.context("missing configuration")?;
        if self.options.config_text.is_some() && new.config_text.is_none() {
            anyhow::bail!("configuration file disappeared");
        }
        let previous = self.backdrop().0;
        new.apply_backdrop(previous, |enable| set_acrylic(self.hwnd, enable))?;
        let old_acrylic = previous == Background::Acrylic;
        let acrylic = new.background == Background::Acrylic;
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let (zoom_steps, font_size) = scaled_font_size(new.font_size, self.zoom_steps);
        if let Err(error) =
            self.renderer
                .reconfigure(dpi, new.opacity, new.font.as_deref(), font_size)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(self.hwnd, old_acrylic);
            }
            return Err(error.into());
        }
        if self.options.resize_only != new.resize_only && self.fullscreen.is_none() {
            unsafe {
                let old = GetWindowLongW(self.hwnd, GWL_STYLE) as u32;
                SetWindowLongW(
                    self.hwnd,
                    GWL_STYLE,
                    ((old & !(WS_OVERLAPPEDWINDOW | WS_POPUP)) | window_style(new.resize_only))
                        as i32,
                );
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        self.renderer.show_status_line(new.show_status_line);
        self.resize(true)?;
        if new.palette != self.options.palette {
            self.session
                .set_default_colors(new.palette.foreground, new.palette.background);
            self.session.set_ansi_palette(new.palette.ansi);
        }
        set_cursor(&self.session, &new);
        self.zoom_steps = zoom_steps;
        self.backdrop_override = None;
        self.renderer.set_synthetic_bold(new.synthetic_bold);
        self.options = new;
        self.leader_deadline = None;
        Ok(())
    }

    fn resize(&mut self, refit: bool) -> Result<()> {
        let (w, h) = client_size(self.hwnd);
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if unsafe { IsIconic(self.hwnd) } != 0 {
            self.blink.stop(self.hwnd);
            return Ok(());
        }
        let geometry_changed = (w, h, dpi) != self.size;
        if w == 0 || h == 0 || (!refit && !geometry_changed) {
            return Ok(());
        }
        // When maximize and fullscreen share the same client rectangle, keep
        // the grid origin through the transition and subsequent font changes.
        if geometry_changed || self.fullscreen.is_none() {
            self.renderer
                .set_fullscreen_layout(self.fullscreen.is_some());
        }
        self.renderer.resize(w, h, dpi)?;
        self.size = (w, h, dpi);
        let cells = grid_for_client(
            w,
            h.saturating_sub(self.renderer.reserved_height()),
            self.renderer.cell_size(),
        );
        if cells != self.cells {
            self.session.resize(cells.0, cells.1)?;
            self.cells = cells;
        }
        if self.hover_cell.is_some() {
            self.refresh_hover_position();
        }
        self.invalidate();
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        if unsafe { IsIconic(self.hwnd) } != 0 {
            return Ok(());
        }
        let (mut frame, link_cursor) = if let Some(search) = &mut self.search {
            (self.session.search_snapshot(search), false)
        } else if let Some((col, row)) = self.hover_cell
            && self.command_palette.is_none()
            && !self.copy_mode
            && !self.dragging
        {
            self.session.snapshot_at_pointer(col, row)
        } else {
            (self.session.snapshot(), false)
        };
        if self.link_cursor != link_cursor {
            self.link_cursor = link_cursor;
            unsafe {
                let mut pt = POINT::default();
                GetCursorPos(&mut pt);
                if WindowFromPoint(pt) == self.hwnd && self.hover_cell.is_some() {
                    SetCursor(LoadCursorW(
                        null_mut(),
                        if link_cursor { IDC_HAND } else { IDC_IBEAM },
                    ));
                }
            }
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
            self.status_line.update(cells, &self.session, &frame, mode);
        }
        if frame.title != self.title {
            self.title.clone_from(&frame.title);
            let title = if self.title.is_empty() {
                "laztty".into()
            } else {
                format!("{} — laztty", self.title)
            };
            unsafe {
                SetWindowTextW(self.hwnd, wide(&title).as_ptr());
            }
        }
        for range in &frame.selection {
            for cell in &mut frame.cells[range.clone()] {
                std::mem::swap(&mut cell.fg, &mut cell.bg);
                cell.fg = self.options.palette.selection_fg.unwrap_or(cell.fg);
                cell.bg = self.options.palette.selection_bg.unwrap_or(cell.bg);
                cell.default_background = false;
            }
        }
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
        if frame.input_position.is_some() {
            let (cw, ch) = self.renderer.cell_size();
            unsafe {
                let imc = ImmGetContext(self.hwnd);
                if !imc.is_null() {
                    if self.composing {
                        let utf16 = ime_string(imc, GCS_COMPSTR);
                        let caret = ImmGetCompositionStringW(imc, GCS_CURSORPOS, null_mut(), 0);
                        let color = self
                            .options
                            .palette
                            .compose_cursor
                            .unwrap_or(frame.cursor_bg);
                        frame.show_preedit_clause(
                            &String::from_utf16_lossy(&utf16),
                            caret.max(0) as usize,
                            ime_target_clause(imc, utf16.len()),
                            color,
                        );
                    }
                    let (col, row) = frame.input_position.unwrap();
                    let x = (u32::from(col) * cw) as i32;
                    let y = (self.renderer.content_top() + u32::from(row) * ch) as i32;
                    let candidate = CANDIDATEFORM {
                        dwIndex: 0,
                        dwStyle: CFS_EXCLUDE,
                        ptCurrentPos: POINT { x, y },
                        rcArea: RECT {
                            left: x,
                            top: y,
                            right: x + cw as i32,
                            bottom: y + ch as i32,
                        },
                    };
                    ImmSetCandidateWindow(imc, &candidate);
                    ImmReleaseContext(self.hwnd, imc);
                }
            }
        }
        if let Some(message) = &self.config_error {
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
        let blink_position = frame
            .cursor
            .filter(|c| {
                self.focused && c.blinking && !self.composing && self.options.blink_rate > 0
            })
            .map(|c| (c.col, c.row));
        self.blink.sync(
            self.hwnd,
            blink_position,
            if blink_position.is_some() {
                self.options.blink_rate
            } else {
                0
            },
        );
        if !self.blink.visible {
            frame.cursor = None;
        }
        if self.composing
            && let Some(color) = self.options.palette.compose_cursor
        {
            frame.cursor_bg = color;
            frame.cursor_border = color;
        }
        self.renderer
            .paint_with_cursor_focus(&frame, self.focused)?;
        Ok(())
    }

    fn copy(&self) -> bool {
        let Some(text) = self.session.selection_text() else {
            return false;
        };
        set_clipboard(self.hwnd, &text);
        true
    }

    fn clear_selection(&mut self) {
        self.session.clear_selection();
        if self.blink.on_input(self.hwnd) {
            self.invalidate();
        }
    }

    fn key(&mut self, vk: u16, lp: LPARAM) -> Result<bool> {
        let mods = modifiers();
        let repeats = ((lp as usize) & 0xffff).max(1);
        if lp & (1 << 30) == 0 {
            self.copy_exit_key = None;
        } else if self.copy_exit_key == Some(vk) {
            return Ok(true);
        }
        if self.copy_mode && !(vk == VK_F4 && mods.alt) {
            return Ok(self.copy_key(vk, mods, repeats));
        }
        if let Some(search) = &mut self.search {
            if self.composing {
                return Ok(false);
            }
            let ctrl = mods.ctrl && !mods.alt;
            match vk {
                VK_ESCAPE => self.session.end_search(self.search.take().unwrap()),
                VK_BACK => crate::search::backspace(search, repeats),
                VK_UP | VK_RETURN => self.session.search_step(search, false, false),
                VK_DOWN => self.session.search_step(search, true, false),
                VK_PRIOR | VK_NEXT => self.session.search_step(search, vk == VK_NEXT, true),
                k if ctrl && (k == u16::from(b'N') || k == u16::from(b'P')) => self
                    .session
                    .search_step(search, k == u16::from(b'N'), false),
                k if ctrl && k == u16::from(b'R') => {
                    search.set_query(search.query().to_owned(), search.kind().next())
                }
                k if ctrl && k == u16::from(b'U') => search.set_query(String::new(), search.kind()),
                _ if matches!(
                    self.options.keys.lookup(vk, mods),
                    Some(Action::CopyTo | Action::CopyOrInterrupt)
                ) =>
                {
                    if let Some(text) = self.session.search_match_text(search) {
                        set_clipboard(self.hwnd, &text);
                    }
                }
                _ if matches!(self.options.keys.lookup(vk, mods), Some(Action::PasteFrom)) => {
                    if let Some(text) = get_clipboard(self.hwnd) {
                        crate::search::append(search, &text);
                    }
                }
                _ => return Ok(false),
            }
            self.invalidate();
            return Ok(true);
        }
        if let Some(palette) = &mut self.command_palette {
            if self.composing {
                return Ok(false);
            }
            let binding = self.options.keys.lookup(vk, mods);
            match vk {
                VK_ESCAPE => self.command_palette = None,
                VK_RETURN => {
                    if let Some(action) = palette.action() {
                        self.command_palette = None;
                        self.perform(action)?;
                    }
                }
                VK_BACK => {
                    for _ in 0..repeats {
                        palette.backspace();
                    }
                }
                VK_UP => palette.move_by(-(repeats as isize)),
                VK_DOWN => palette.move_by(repeats as isize),
                k if palette.is_launcher()
                    && mods.ctrl
                    && !mods.alt
                    && matches!(k, 0x50 | 0x4b) =>
                {
                    palette.move_by(-(repeats as isize))
                }
                k if palette.is_launcher()
                    && mods.ctrl
                    && !mods.alt
                    && matches!(k, 0x4e | 0x4a) =>
                {
                    palette.move_by(repeats as isize)
                }
                VK_HOME => palette.move_by(isize::MIN),
                VK_END => palette.move_by(isize::MAX),
                VK_PRIOR => palette.move_by(-(self.cells.1 as isize)),
                VK_NEXT => palette.move_by(self.cells.1 as isize),
                _ if matches!(
                    binding,
                    Some(Action::ActivateCommandPalette | Action::ShowLauncher)
                ) =>
                {
                    self.command_palette = None
                }
                _ if matches!(binding, Some(Action::PasteFrom)) => {
                    if let Some(s) = get_clipboard(self.hwnd) {
                        palette.type_text(&s);
                    }
                }
                _ => return Ok(false),
            }
            self.invalidate();
            return Ok(true);
        }
        let now = Instant::now();
        let prefix = self.options.keys.leader_timeout(vk, mods);
        if prefix.is_some() && lp & (1 << 30) != 0 {
            return Ok(true);
        }
        if self.leader_deadline.is_some_and(|end| now < end) {
            // A modifier may be pressed between the prefix and the bound key.
            if matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN) {
                return Ok(true);
            }
            self.leader_deadline = None;
            if let Some(action) = self.options.keys.with_leader(vk, mods).cloned() {
                self.perform(action)?;
            }
            return Ok(true);
        }
        if let Some(timeout) = prefix {
            self.leader_deadline = Some(now + timeout);
            return Ok(true);
        }
        if let Some(action) = self.options.keys.lookup(vk, mods).cloned() {
            self.perform(action)?;
            return Ok(true);
        }
        if vk == VK_F4 && (mods.alt || lp & (1 << 29) != 0) {
            unsafe {
                PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            }
            return Ok(true);
        }
        let key = match vk {
            VK_SPACE if mods.ctrl && !mods.alt => Key::Space,
            VK_UP => Key::Up,
            VK_DOWN => Key::Down,
            VK_LEFT => Key::Left,
            VK_RIGHT => Key::Right,
            VK_HOME => Key::Home,
            VK_END => Key::End,
            VK_INSERT => Key::Insert,
            VK_DELETE => Key::Delete,
            VK_PRIOR => Key::PageUp,
            VK_NEXT => Key::PageDown,
            VK_RETURN => Key::Enter,
            VK_TAB => Key::Tab,
            VK_BACK => Key::Backspace,
            VK_ESCAPE => Key::Escape,
            VK_F1..=VK_F24 => Key::Function((vk - VK_F1 + 1) as u8),
            // A translated control byte alone loses the physical key: ConPTY
            // can reconstruct Ctrl+Backspace from Ctrl+H, or Tab from Ctrl+I.
            0x41..=0x5a if mods.ctrl && !mods.alt && !self.composing => Key::ControlLetter {
                letter: vk as u8,
                scan: (lp >> 16) as u8,
            },
            _ => return Ok(false),
        };
        self.clear_selection();
        for _ in 0..repeats {
            self.session.key(key, mods)?;
        }
        Ok(true)
    }

    fn backdrop(&self) -> (Background, f32) {
        self.backdrop_override
            .unwrap_or((self.options.background, self.options.opacity))
    }

    fn zoom_by(&mut self, delta: Option<i32>) -> Result<()> {
        let base = self.options.font_size;
        let step = delta.map_or(0, |change| self.zoom_steps.saturating_add(change));
        let (step, next) = scaled_font_size(base, step);
        if step == self.zoom_steps {
            return Ok(());
        }
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let opacity = self.backdrop().1;
        self.renderer
            .reconfigure(dpi, opacity, self.options.font.as_deref(), next)?;
        self.zoom_steps = step;
        self.resize(true)
    }

    fn toggle_backdrop(&mut self) -> Result<()> {
        let was_acrylic = self.backdrop().0 == Background::Acrylic;
        let next = if was_acrylic {
            (Background::Transparent, 0.7)
        } else {
            (Background::Acrylic, 0.)
        };
        set_acrylic(self.hwnd, !was_acrylic)?;
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if let Err(error) = self.renderer.reconfigure(
            dpi,
            next.1,
            self.options.font.as_deref(),
            scaled_font_size(self.options.font_size, self.zoom_steps).1,
        ) {
            let _ = set_acrylic(self.hwnd, was_acrylic);
            return Err(error.into());
        }
        self.backdrop_override = Some(next);
        self.invalidate();
        Ok(())
    }

    fn cell_under_pointer(&self, pt: POINT) -> Option<(u16, u16)> {
        let (cw, ch) = self.renderer.cell_size();
        let x = u32::try_from(pt.x).ok()?;
        let y = u32::try_from(pt.y)
            .ok()?
            .checked_sub(self.renderer.content_top())?;
        let (col, row) = (x / cw, y / ch);
        (col < u32::from(self.cells.0) && row < u32::from(self.cells.1))
            .then_some((col as u16, row as u16))
    }

    fn refresh_hover_position(&mut self) {
        unsafe {
            let mut pt = POINT::default();
            self.hover_cell = if GetCursorPos(&mut pt) != 0
                && WindowFromPoint(pt) == self.hwnd
                && ScreenToClient(self.hwnd, &mut pt) != 0
            {
                self.cell_under_pointer(pt)
            } else {
                None
            };
        }
    }

    fn pointer_cell(&self, pt: POINT) -> (u16, u16, bool) {
        let (cw, ch) = self.renderer.cell_size();
        let x = pt.x.max(0) as u32;
        let right = pt.x >= 0 && (x >= cw * u32::from(self.cells.0) || x % cw >= cw.div_ceil(2));
        (
            (x / cw).min(u32::from(self.cells.0 - 1)) as u16,
            ((pt.y.max(0) as u32).saturating_sub(self.renderer.content_top()) / ch)
                .min(u32::from(self.cells.1 - 1)) as u16,
            right,
        )
    }

    fn extend_drag(&self) {
        let (col, row, right) = self.pointer_cell(self.drag_point);
        self.session.selection_extend(col, row, right);
    }

    fn set_drag_scroll(&mut self, amount: i32) {
        if self.drag_scroll == amount {
            return;
        }
        if amount == 0 {
            unsafe {
                KillTimer(self.hwnd, DRAG_TIMER);
            }
        } else if self.drag_scroll == 0 {
            unsafe {
                SetTimer(self.hwnd, DRAG_TIMER, 50, None);
            }
        }
        self.drag_scroll = amount;
    }

    fn spawn_window(&self, entry: Option<&crate::config::LaunchCommand>) -> Result<()> {
        let base = self
            .session
            .working_directory()
            .unwrap_or_else(|| self.options.cwd.clone());
        let cwd = entry
            .and_then(|item| item.cwd.as_ref())
            .map_or_else(|| base.clone(), |path| base.join(path));
        ensure!(cwd.is_dir(), "Directory not found: {}", cwd.display());
        let mut child = std::process::Command::new(std::env::current_exe()?);
        child.args(&self.options.window_args).arg("--cwd").arg(cwd);
        if let Some(item) = entry {
            child.arg("--").args(&item.args);
        }
        child.spawn().context("start new terminal window")?;
        Ok(())
    }

    fn perform(&mut self, action: Action) -> Result<()> {
        match action {
            Action::ActivateCopyMode => {
                if !self.dragging && self.app_button.is_none() {
                    self.copy_mode = true;
                    self.wheel_remainder = 0;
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
                    self.wheel_remainder = 0;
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
                    self.wheel_remainder = 0;
                    self.invalidate();
                }
            }
            Action::CopyTo => {
                self.copy();
            }
            Action::CopyOrInterrupt => {
                if !self.copy() {
                    self.clear_selection();
                    self.session.write(&[3])?;
                }
            }
            Action::PasteFrom => {
                if let Some(s) = get_clipboard(self.hwnd) {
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
            Action::CloseCurrentPane(confirm) => unsafe {
                PostMessageW(
                    self.hwnd,
                    if confirm { CONFIRM_CLOSE } else { WM_CLOSE },
                    0,
                    0,
                );
            },
            Action::MinimizeWindow => unsafe {
                ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            Action::ToggleMaximizeWindow => unsafe {
                if let Some(full) = self.fullscreen.take() {
                    full.restore(self.hwnd, window_style(self.options.resize_only));
                }
                ShowWindow(
                    self.hwnd,
                    if IsZoomed(self.hwnd) != 0 {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
                self.resize(true)?;
            },
            Action::ToggleFullScreen => {
                if let Some(full) = self.fullscreen.take() {
                    full.restore(self.hwnd, window_style(self.options.resize_only));
                } else {
                    self.fullscreen = Fullscreen::enter(self.hwnd);
                }
                self.resize(true)?;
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

    fn input(&mut self, id: u32, wp: WPARAM, lp: LPARAM) -> Result<()> {
        if matches!(id, WM_CHAR | WM_SYSCHAR | WM_UNICHAR) {
            let c = if id == WM_UNICHAR {
                char::from_u32(wp as u32)
            } else {
                let u = wp as u16;
                if (0xd800..=0xdbff).contains(&u) {
                    self.surrogate = Some(u);
                    return Ok(());
                }
                if let Some(high) = self
                    .surrogate
                    .take()
                    .filter(|_| (0xdc00..=0xdfff).contains(&u))
                {
                    char::from_u32(
                        0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(u) - 0xdc00),
                    )
                } else {
                    char::from_u32(u32::from(u))
                }
            };
            if let Some(c) = c {
                if self.copy_mode {
                    if let Some(command) = copy_mode::character(c) {
                        for _ in 0..((lp as usize) & 0xffff).max(1) {
                            self.session.copy_command(command);
                        }
                    }
                    return Ok(());
                }
                if let Some(search) = &mut self.search {
                    if !c.is_control() {
                        crate::search::append(
                            search,
                            &c.to_string().repeat(((lp as usize) & 0xffff).max(1)),
                        );
                        self.invalidate();
                    }
                    return Ok(());
                }
                if let Some(palette) = &mut self.command_palette {
                    if !c.is_control() {
                        let mut action = None;
                        for _ in 0..((lp as usize) & 0xffff).max(1) {
                            action = palette.input_char(c, self.cells);
                            if action.is_some() {
                                break;
                            }
                        }
                        if let Some(action) = action {
                            self.command_palette = None;
                            self.perform(action)?;
                        }
                        self.invalidate();
                    }
                    return Ok(());
                }
                let mut text = String::new();
                for _ in 0..((lp as usize) & 0xffff).max(1) {
                    if id == WM_SYSCHAR {
                        text.push('\x1b');
                    }
                    text.push(c);
                }
                self.clear_selection();
                self.session.text(&text)?;
            }
            return Ok(());
        }
        if id == WM_CAPTURECHANGED {
            self.pressed_link = None;
            self.dragging = false;
            self.set_drag_scroll(0);
            self.app_button = None;
            return Ok(());
        }
        if id == WM_MOUSELEAVE {
            self.hover_cell = None;
            if self.link_cursor {
                self.invalidate();
            }
            return Ok(());
        }
        let mut pt = POINT {
            x: lp as i16 as i32,
            y: (lp >> 16) as i16 as i32,
        };
        if id == WM_MOUSEWHEEL {
            unsafe {
                ScreenToClient(self.hwnd, &mut pt);
            }
        }
        let pane_end =
            self.renderer.content_top() + u32::from(self.cells.1) * self.renderer.cell_size().1;
        let (col, row, right) = self.pointer_cell(pt);
        let body_cell = self.cell_under_pointer(pt);
        if id == WM_MOUSEMOVE {
            let next = body_cell;
            if next != self.hover_cell {
                if self.hover_cell.is_none() && next.is_some() {
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        TrackMouseEvent(&mut tracking);
                    }
                }
                self.hover_cell = next;
                if next.is_none() && self.link_cursor && !self.dragging {
                    unsafe {
                        SetCursor(LoadCursorW(null_mut(), IDC_IBEAM));
                    }
                }
                if self.link_cursor
                    || (!self.dragging
                        && next.is_some()
                        && self.command_palette.is_none()
                        && self.search.is_none()
                        && !self.session.modes().mouse_reporting
                        && self.session.link_target(col, row).is_some())
                {
                    self.invalidate();
                }
            }
        }
        if self.options.show_status_line
            && pt.y >= pane_end as i32
            && !self.dragging
            && self.app_button.is_none()
        {
            return Ok(());
        }
        if self.search.is_some() || self.copy_mode {
            if id == WM_MOUSEWHEEL {
                self.wheel_remainder += (wp >> 16) as i16 as i32;
                self.session.scroll(self.wheel_remainder / 120 * 3);
                self.wheel_remainder %= 120;
            }
            return Ok(());
        }
        if let Some(palette) = &mut self.command_palette {
            match id {
                WM_MOUSEWHEEL => {
                    self.wheel_remainder += (wp >> 16) as i16 as i32;
                    palette.move_by(-(self.wheel_remainder / 120) as isize);
                    self.wheel_remainder %= 120;
                    self.invalidate();
                }
                WM_LBUTTONDOWN => palette.press(col, row, self.cells),
                WM_LBUTTONUP => {
                    let (dismiss, action) = palette.release(col, row, self.cells);
                    if dismiss {
                        self.command_palette = None;
                    }
                    if let Some(action) = action {
                        self.perform(action)?;
                    }
                    self.invalidate();
                }
                _ => (),
            }
            return Ok(());
        }
        // Win32 records Shift and Ctrl in the button, motion, and wheel messages.
        let mods = Modifiers {
            shift: wp & 4 != 0, // MK_SHIFT
            ctrl: wp & 8 != 0,  // MK_CONTROL
            ..modifiers()
        };
        if id == WM_MOUSEWHEEL {
            self.pressed_link = None;
        }
        let modes = self.session.modes();
        let forward = !mods.shift && !self.dragging;
        let report = forward && modes.mouse_reporting;
        if id == WM_MOUSEWHEEL {
            self.wheel_remainder += (wp >> 16) as i16 as i32;
            let ticks = self.wheel_remainder / 120;
            self.wheel_remainder %= 120;
            if ticks == 0 {
                return Ok(());
            }
            if forward && !mods.alt && mods.ctrl {
                self.zoom_by(Some(ticks))?;
            } else if report {
                let event = if ticks > 0 {
                    MouseEvent::WheelUp
                } else {
                    MouseEvent::WheelDown
                };
                for _ in 0..ticks.unsigned_abs() {
                    self.session.mouse(event, col, row, mods)?;
                }
            } else if forward && modes.alternate_screen && modes.alternate_scroll {
                let key = if ticks > 0 { Key::Up } else { Key::Down };
                for _ in 0..ticks.unsigned_abs() * 3 {
                    self.session.key(key, Modifiers::default())?;
                }
            } else {
                self.session.scroll(ticks * 3);
                if self.dragging {
                    self.drag_point = pt;
                    self.extend_drag();
                }
            }
            return Ok(());
        }
        let button = match id {
            WM_LBUTTONDOWN | WM_LBUTTONUP => Some(MouseButton::Left),
            WM_MBUTTONDOWN | WM_MBUTTONUP => Some(MouseButton::Middle),
            WM_RBUTTONDOWN | WM_RBUTTONUP => Some(MouseButton::Right),
            _ => None,
        };
        match id {
            WM_MBUTTONDOWN | WM_RBUTTONDOWN
                if !self.options.report_unmodified_auxiliary_buttons
                    && !mods.alt
                    && !mods.shift
                    && !mods.ctrl =>
            {
                return Ok(());
            }
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN if report => {
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.app_button = button;
                self.session
                    .mouse(MouseEvent::Press(button.unwrap()), col, row, mods)?;
            }
            WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP if self.app_button == button => {
                self.session
                    .mouse(MouseEvent::Release(button.unwrap()), col, row, mods)?;
                self.app_button = None;
                unsafe {
                    ReleaseCapture();
                }
            }
            WM_MOUSEMOVE if report => {
                self.session
                    .mouse(MouseEvent::Move(self.app_button), col, row, mods)?
            }
            WM_LBUTTONDOWN if !mods.ctrl => {
                self.dragging = true;
                self.drag_point = pt;
                let single = if mods.shift && !modes.mouse_reporting {
                    self.session
                        .selection_shift_click(col, row, right, mods.alt);
                    true
                } else {
                    let kind = if mods.alt {
                        SelectionKind::Block
                    } else {
                        self.clicks.at(pt.x, pt.y)
                    };
                    self.session.selection_start(col, row, right, kind);
                    kind == SelectionKind::Simple
                };
                self.pressed_link =
                    if single && body_cell.is_some() && !mods.alt && !modes.mouse_reporting {
                        self.session.link_target(col, row)
                    } else {
                        None
                    };
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            WM_MOUSEMOVE | WM_LBUTTONUP if self.dragging => {
                let moved = self.pointer_cell(self.drag_point) != (col, row, right);
                self.drag_point = pt;
                if moved {
                    self.pressed_link = None;
                    self.extend_drag();
                }
                if id == WM_LBUTTONUP {
                    let copied = self.copy();
                    let open = self.pressed_link.take().filter(|target| {
                        !copied
                            && body_cell.is_some()
                            && !mods.alt
                            && !mods.ctrl
                            && !modes.mouse_reporting
                            && self.session.link_target(col, row).as_ref() == Some(target)
                    });
                    self.dragging = false;
                    self.set_drag_scroll(0);
                    unsafe {
                        ReleaseCapture();
                    }
                    if let Some(target) = open {
                        open_web_link(self.hwnd, &target);
                    }
                } else {
                    let ch = self.renderer.cell_size().1 as i32;
                    let height = pane_end as i32;
                    let amount = if pt.y < 0 {
                        1 + (-pt.y - 1) / ch
                    } else if pt.y >= height {
                        -1 - (pt.y - height) / ch
                    } else {
                        0
                    };
                    self.set_drag_scroll(amount.clamp(-20, 20));
                }
            }
            _ => (),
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

fn scaled_font_size(base: f32, step: i32) -> (i32, f32) {
    const STEP: f64 = 1.1;
    let base = f64::from(base);
    let min = base.min(1.);
    let max = 256.;
    let step = step.clamp(
        (min / base).log(STEP).floor() as i32,
        (max / base).log(STEP).ceil() as i32,
    );
    (step, (base * STEP.powi(step)).clamp(min, max) as f32)
}

fn status_line_contains(point: POINT, (width, height): (u32, u32), row_height: u32) -> bool {
    let (Ok(x), Ok(y)) = (u32::try_from(point.x), u32::try_from(point.y)) else {
        return false;
    };
    x < width && y < height && y >= height.saturating_sub(row_height)
}

fn window_drag_modifiers(wp: WPARAM) -> bool {
    let down = |key: u16| unsafe { GetKeyState(i32::from(key)) < 0 };
    let win = down(VK_LWIN) || down(VK_RWIN);
    is_window_drag_chord(wp, down(VK_MENU), win)
}

fn is_window_drag_chord(wp: WPARAM, alt: bool, win: bool) -> bool {
    let ctrl_shift = wp & 12; // MK_CONTROL | MK_SHIFT on the button event.
    !alt && ((ctrl_shift == 12 && !win) || (ctrl_shift == 0 && win))
}

fn modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) < 0 };
    Modifiers {
        shift: down(VK_SHIFT),
        ctrl: down(VK_CONTROL),
        alt: down(VK_MENU),
    }
}

struct Clipboard;
impl Clipboard {
    fn open(hwnd: HWND) -> Option<Self> {
        (unsafe { OpenClipboard(hwnd) } != 0).then(|| Self)
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

fn get_clipboard(hwnd: HWND) -> Option<String> {
    let _clip = Clipboard::open(hwnd)?;
    read_unicode(unsafe { GetClipboardData(UNICODE_TEXT) })
}

fn read_unicode(handle: HGLOBAL) -> Option<String> {
    unsafe {
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        let data = std::slice::from_raw_parts(ptr, GlobalSize(handle) / 2);
        let len = data.iter().position(|&c| c == 0).unwrap_or(data.len());
        let text = String::from_utf16_lossy(&data[..len]);
        GlobalUnlock(handle);
        Some(text)
    }
}

fn set_clipboard(hwnd: HWND, s: &str) {
    let Some(_clip) = Clipboard::open(hwnd) else {
        return;
    };
    let Some(handle) = unicode_memory(s) else {
        return;
    };
    unsafe {
        if EmptyClipboard() == 0 || SetClipboardData(UNICODE_TEXT, handle).is_null() {
            GlobalFree(handle);
        }
    }
}

fn unicode_memory(s: &str) -> Option<HGLOBAL> {
    let data = wide(s);
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u16>();
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            GlobalUnlock(handle);
            return Some(handle);
        }
        GlobalFree(handle);
        None
    }
}
