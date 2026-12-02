use std::ptr::{null, null_mut};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::options::{Background, Options};
use crate::{config::Action, watch::ConfigWatcher};
use anyhow::{Context, Result, ensure};
use laztty_core::{Frame, Key, Modifiers, MouseButton, MouseEvent, TerminalSession};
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
const INPUT: u32 = WM_APP + 0x1000;
const INITIAL_COLS: u16 = 100;
const INITIAL_ROWS: u16 = 30;
const UNICODE_TEXT: u32 = 13; // CF_UNICODETEXT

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

// Window messages can arrive recursively during IME, clipboard or sizing calls.
// Forward owned scalar input to the message loop, which has exclusive ownership of Host.
unsafe extern "system" fn window_proc(hwnd: HWND, id: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match id {
            WM_PAINT => {
                let mut paint = std::mem::zeroed();
                BeginPaint(hwnd, &mut paint);
                EndPaint(hwnd, &paint);
                PostMessageW(hwnd, DRAW, 0, 0);
            }
            WM_ERASEBKGND => return 1,
            WM_NCCALCSIZE
                if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION == 0
                    && IsZoomed(hwnd) == 0 =>
            {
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
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                if style & WS_CAPTION == 0 && IsZoomed(hwnd) == 0 {
                    let mut rect: RECT = std::mem::zeroed();
                    GetWindowRect(hwnd, &mut rect);
                    let x = lp as i16 as i32;
                    let y = (lp >> 16) as i16 as i32;
                    let dpi = GetDpiForWindow(hwnd);
                    let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                    let top = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding;
                    let side = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding;
                    if y >= rect.top && y < rect.top + top && x >= rect.left && x < rect.right {
                        return if x < rect.left + side {
                            HTTOPLEFT
                        } else if x >= rect.right - side {
                            HTTOPRIGHT
                        } else {
                            HTTOP
                        } as isize;
                    }
                }
                if hit == HTCLIENT as isize
                    && style & WS_CAPTION == 0
                    && GetKeyState(i32::from(VK_MENU)) < 0
                {
                    return HTCAPTION as isize;
                }
                return hit;
            }
            WM_SIZE => {
                PostMessageW(hwnd, RESIZE, 0, 0);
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
            WM_CHAR | WM_SYSCHAR | WM_MOUSEWHEEL | WM_LBUTTONDOWN | WM_LBUTTONUP
            | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEMOVE
            | WM_CAPTURECHANGED => {
                PostMessageW(hwnd, INPUT + id, wp, lp);
            }
            WM_UNICHAR if wp == 0xffff => return 1,
            WM_UNICHAR => {
                PostMessageW(hwnd, INPUT + id, wp, lp);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, id, wp, lp),
        }
        0
    }
}

pub fn run(options: Options) -> Result<()> {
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
        if options.background == Background::Acrylic {
            set_acrylic(hwnd, true)?;
        }
        let dpi = GetDpiForWindow(hwnd);
        let mut renderer = Renderer::new(
            hwnd as isize,
            dpi,
            options.opacity,
            options.font.as_deref(),
            options.font_size,
        )?;
        let (cw, ch) = renderer.cell_size();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: (cw * u32::from(INITIAL_COLS)) as i32,
            bottom: (ch * u32::from(INITIAL_ROWS)) as i32,
        };
        AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi);
        if options.resize_only {
            rect.top = 0;
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let (w, h) = client_size(hwnd);
        renderer.resize(w, h, dpi)?;
        let queued = Arc::new(AtomicBool::new(false));
        let wake = queued.clone();
        let handle = hwnd as isize;
        let session = TerminalSession::spawn_with_color(
            options.command.clone(),
            INITIAL_COLS,
            INITIAL_ROWS,
            options.color_output,
            move || {
                if !wake.swap(true, Ordering::AcqRel) {
                    PostMessageW(handle as HWND, OUTPUT, 0, 0);
                }
            },
        )
        .context("launch terminal process")?;
        session.set_default_colors(options.palette.foreground, options.palette.background);
        session.set_ansi_palette(options.palette.ansi);
        let _watcher = options
            .config_path
            .as_deref()
            .map(|path| {
                ConfigWatcher::new(path, move || {
                    PostMessageW(handle as HWND, CONFIG_CHANGED, 0, 0);
                })
            })
            .transpose()?;
        let mut host = Host {
            hwnd,
            session,
            renderer,
            size: (w, h, dpi),
            cells: (INITIAL_COLS, INITIAL_ROWS),
            title: String::new(),
            surrogate: None,
            selection: None,
            dragging: false,
            wheel_remainder: 0,
            app_button: None,
            options,
            config_error: None,
        };
        ShowWindow(hwnd, SW_SHOWNORMAL);
        let result = host.messages(&queued);
        host.session.shutdown();
        result
    }
}

fn window_style(resize_only: bool) -> u32 {
    if resize_only {
        WS_POPUP | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
    } else {
        WS_OVERLAPPEDWINDOW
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

type Position = (u16, u16); // row, column in the visible grid
struct Host {
    hwnd: HWND,
    session: TerminalSession,
    renderer: Renderer,
    size: (u32, u32, u32),
    cells: (u16, u16),
    title: String,
    surrogate: Option<u16>,
    selection: Option<(Position, Position)>,
    dragging: bool,
    wheel_remainder: i32,
    app_button: Option<MouseButton>,
    options: Options,
    config_error: Option<String>,
}

impl Host {
    fn messages(&mut self, queued: &AtomicBool) -> Result<()> {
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
                    return Ok(());
                }
                if msg.hwnd != self.hwnd {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    continue;
                }
                match msg.message {
                    OUTPUT | DRAW => {
                        // A retained composition frame satisfies both PTY output and
                        // native expose/selection damage already queued for this HWND.
                        let mut pending = std::mem::zeroed();
                        while PeekMessageW(&mut pending, self.hwnd, OUTPUT, DRAW, PM_REMOVE) != 0 {
                            if pending.message == WM_QUIT {
                                return Ok(());
                            }
                        }
                        queued.store(false, Ordering::Release);
                        ValidateRect(self.hwnd, null());
                        if self.session.exited() {
                            DestroyWindow(self.hwnd);
                        } else {
                            self.paint()?;
                        }
                    }
                    RESIZE => self.resize()?,
                    CONFIG_CHANGED => {
                        SetTimer(self.hwnd, CONFIG_TIMER, 150, None);
                    }
                    WM_TIMER if msg.wParam == CONFIG_TIMER => {
                        KillTimer(self.hwnd, CONFIG_TIMER);
                        self.reload(false);
                    }
                    FOCUS => {
                        if self.session.modes().focus_reporting {
                            self.session.write(if msg.wParam != 0 {
                                b"\x1b[I"
                            } else {
                                b"\x1b[O"
                            })?;
                        }
                        self.surrogate = None;
                    }
                    WM_KEYDOWN | WM_SYSKEYDOWN if self.key(msg.wParam as u16, msg.lParam)? => (),
                    WM_CHAR | WM_SYSCHAR | WM_UNICHAR | WM_MOUSEWHEEL | WM_LBUTTONDOWN
                    | WM_LBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_RBUTTONDOWN
                    | WM_RBUTTONUP | WM_MOUSEMOVE => {
                        self.input(msg.message, msg.wParam, msg.lParam)?;
                    }
                    n if (INPUT..INPUT + 0x400).contains(&n) => {
                        self.input(n - INPUT, msg.wParam, msg.lParam)?
                    }
                    _ => {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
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
        let new =
            Options::load(std::env::args().skip(1), false)?.context("missing configuration")?;
        if self.options.config_text.is_some() && new.config_text.is_none() {
            anyhow::bail!("configuration file disappeared");
        }
        let old_acrylic = self.options.background == Background::Acrylic;
        let acrylic = new.background == Background::Acrylic;
        if old_acrylic != acrylic {
            set_acrylic(self.hwnd, acrylic)?;
        }
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if let Err(error) =
            self.renderer
                .reconfigure(dpi, new.opacity, new.font.as_deref(), new.font_size)
        {
            if old_acrylic != acrylic {
                let _ = set_acrylic(self.hwnd, old_acrylic);
            }
            return Err(error.into());
        }
        if self.options.resize_only != new.resize_only {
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
        self.size = (0, 0, 0);
        self.resize()?;
        if new.palette != self.options.palette {
            self.session
                .set_default_colors(new.palette.foreground, new.palette.background);
            self.session.set_ansi_palette(new.palette.ansi);
        }
        self.options = new;
        Ok(())
    }

    fn resize(&mut self) -> Result<()> {
        let (w, h) = client_size(self.hwnd);
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if w == 0 || h == 0 || (w, h, dpi) == self.size {
            return Ok(());
        }
        self.renderer.resize(w, h, dpi)?;
        self.size = (w, h, dpi);
        let (cw, ch) = self.renderer.cell_size();
        let cells = (
            (w / cw).clamp(2, u16::MAX as u32) as u16,
            (h / ch).clamp(1, u16::MAX as u32) as u16,
        );
        if cells != self.cells {
            self.session.resize(cells.0, cells.1)?;
            self.cells = cells;
            self.selection = None;
        }
        self.invalidate();
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        if unsafe { IsIconic(self.hwnd) } != 0 {
            return Ok(());
        }
        let mut frame = self.session.snapshot();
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
        if let Some((start, end)) = self.range(&frame) {
            for cell in &mut frame.cells[start..=end] {
                std::mem::swap(&mut cell.fg, &mut cell.bg);
                cell.default_background = false;
            }
        }
        if let Some(cursor) = &frame.cursor {
            let (cw, ch) = self.renderer.cell_size();
            unsafe {
                let imc = ImmGetContext(self.hwnd);
                if !imc.is_null() {
                    let form = COMPOSITIONFORM {
                        dwStyle: CFS_POINT,
                        ptCurrentPos: POINT {
                            x: (u32::from(cursor.col) * cw) as i32,
                            y: (u32::from(cursor.row) * ch) as i32,
                        },
                        ..std::mem::zeroed()
                    };
                    ImmSetCompositionWindow(imc, &form);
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
        self.renderer.paint(&frame)?;
        Ok(())
    }

    fn range(&self, frame: &Frame) -> Option<(usize, usize)> {
        let (a, b) = self.selection?;
        let index =
            |(row, col): Position| usize::from(row) * usize::from(frame.cols) + usize::from(col);
        let (a, b) = (index(a.min(b)), index(a.max(b)));
        if a == b || b >= frame.cells.len() {
            None
        } else {
            Some((a, b))
        }
    }

    fn copy(&self) {
        let frame = self.session.snapshot();
        let Some((start, end)) = self.range(&frame) else {
            return;
        };
        let cols = usize::from(frame.cols);
        let mut lines = Vec::new();
        for row in start / cols..=end / cols {
            let mut s = String::new();
            for cell in &frame.cells[start.max(row * cols)..=end.min((row + 1) * cols - 1)] {
                if !cell.wide_spacer {
                    if cell.text.is_empty() {
                        s.push(' ');
                    } else {
                        s.push_str(&cell.text);
                    }
                }
            }
            s.truncate(s.trim_end_matches(' ').len());
            lines.push(s);
        }
        set_clipboard(self.hwnd, &lines.join("\r\n"));
    }

    fn clear_selection(&mut self) {
        if self
            .selection
            .take()
            .is_some_and(|(start, end)| start != end)
        {
            self.invalidate();
        }
    }

    fn key(&mut self, vk: u16, lp: LPARAM) -> Result<bool> {
        let mods = modifiers();
        let repeats = ((lp as usize) & 0xffff).max(1);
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
        if mods.ctrl && !mods.alt && vk == VK_SPACE {
            self.clear_selection();
            self.session.write(&vec![0; repeats])?;
            return Ok(true);
        }
        let key = match vk {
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
            _ => return Ok(false),
        };
        self.clear_selection();
        for _ in 0..repeats {
            self.session.key(key, mods)?;
        }
        Ok(true)
    }

    fn perform(&mut self, action: Action) -> Result<()> {
        match action {
            Action::CopyTo => self.copy(),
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
                self.clear_selection();
                self.session.scroll(-i32::from(lines));
            }
            Action::ScrollByPage(pages) => {
                self.clear_selection();
                self.session
                    .scroll(-i32::from(pages) * i32::from(self.cells.1));
            }
            Action::ReloadConfiguration => self.reload(true),
            Action::CloseCurrentPane(confirm) => unsafe {
                if !confirm
                    || MessageBoxW(
                        self.hwnd,
                        wide("Close this terminal?").as_ptr(),
                        wide("laztty").as_ptr(),
                        MB_YESNO | MB_ICONQUESTION,
                    ) == IDYES
                {
                    PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                }
            },
            Action::MinimizeWindow => unsafe {
                ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            Action::ToggleMaximizeWindow => unsafe {
                ShowWindow(
                    self.hwnd,
                    if IsZoomed(self.hwnd) != 0 {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
            },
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
            self.dragging = false;
            self.app_button = None;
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
        let (cw, ch) = self.renderer.cell_size();
        let (col, row) = (
            (pt.x.max(0) as u32 / cw).min(u32::from(self.cells.0 - 1)) as u16,
            (pt.y.max(0) as u32 / ch).min(u32::from(self.cells.1 - 1)) as u16,
        );
        let mods = modifiers();
        let report = !mods.shift && !self.dragging && self.session.modes().mouse_reporting;
        if id == WM_MOUSEWHEEL {
            self.wheel_remainder += (wp >> 16) as i16 as i32;
            let ticks = self.wheel_remainder / 120;
            self.wheel_remainder %= 120;
            if report {
                let event = if ticks > 0 {
                    MouseEvent::WheelUp
                } else {
                    MouseEvent::WheelDown
                };
                for _ in 0..ticks.unsigned_abs() {
                    self.session.mouse(event, col, row, mods)?;
                }
            } else if ticks != 0 {
                self.clear_selection();
                self.session.scroll(ticks * 3);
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
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN if report => {
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.app_button = button;
                self.session
                    .mouse(MouseEvent::Press(button.unwrap()), col, row, mods)?;
            }
            WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP if self.app_button.is_some() => {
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
            WM_LBUTTONDOWN => {
                self.clear_selection();
                self.dragging = true;
                self.selection = Some(((row, col), (row, col)));
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            WM_MOUSEMOVE | WM_LBUTTONUP if self.dragging => {
                if let Some((_, end)) = &mut self.selection
                    && *end != (row, col)
                {
                    *end = (row, col);
                    self.invalidate();
                }
                if id == WM_LBUTTONUP {
                    self.dragging = false;
                    unsafe {
                        ReleaseCapture();
                    }
                }
            }
            _ => (),
        }
        Ok(())
    }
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
    unsafe {
        let handle = GetClipboardData(UNICODE_TEXT);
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
    let data = wide(s);
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
        if handle.is_null() {
            return;
        }
        let ptr = GlobalLock(handle).cast::<u16>();
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            GlobalUnlock(handle);
            if EmptyClipboard() != 0 && !SetClipboardData(UNICODE_TEXT, handle).is_null() {
                return;
            }
        }
        GlobalFree(handle);
    }
}
