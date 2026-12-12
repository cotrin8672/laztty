use super::{
    Host, Wake,
    dispatch::{Model, WindowDispatch, WindowEvent},
};
use crate::gui::window_dpi;
use anyhow::{Result, ensure};
use std::ptr::{null, null_mut};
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
use winit::window::Fullscreen;

pub(super) const CONFIRM_CLOSE: u32 = WM_APP + 7;
pub(super) const NON_RUDE_WINDOW: *const u16 = windows_sys::w!("NonRudeHWND");

pub(super) fn wide(s: &str) -> Vec<u16> {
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

pub(super) fn mark_windowed(hwnd: HWND) -> Result<()> {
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
pub(super) unsafe extern "system" fn window_proc(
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

pub(super) fn open_web_link(hwnd: HWND, url: &str) {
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

impl Host {
    pub(super) fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) -> Result<()> {
        if fullscreen.is_some() {
            // SAFETY: `self.hwnd` is live and `NON_RUDE_WINDOW` is a static UTF-16 string.
            unsafe { RemovePropW(self.hwnd, NON_RUDE_WINDOW) };
        } else {
            mark_windowed(self.hwnd)?;
        }
        self.window.set_fullscreen(fullscreen);
        Ok(())
    }

    pub(super) fn sync_taskbar_order(&mut self) {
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
