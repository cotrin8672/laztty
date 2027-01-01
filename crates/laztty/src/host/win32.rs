use super::dispatch::WindowDispatch;
use crate::gui::{Wake, WindowEvent, window_dpi};
use anyhow::{Context, Result, ensure};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{
        GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        ScreenToClient,
    },
    UI::{
        Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*,
        WindowsAndMessaging::*,
    },
};
use winit::window::Fullscreen;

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

// Look at native ingress before winit can buffer a button event. Pair this
// with the same opt-in target on host cancellation and SendMouseInput.
#[inline]
fn trace_webview_pointer(hwnd: HWND, message: u32, lp: LPARAM) {
    let kind = match message {
        WM_LBUTTONDOWN => "left_down",
        WM_LBUTTONUP => "left_up",
        WM_MOUSELEAVE => "leave",
        WM_CAPTURECHANGED if lp as HWND != hwnd => "capture_changed",
        _ => return,
    };
    tracing::debug!(target: "laztty::webview_input",
        pid = std::process::id(), kind,
        // SAFETY: GetCapture takes no arguments and may return a null HWND.
        owns_capture = (unsafe { GetCapture() }) == hwnd,
        "WebView native pointer ingress");
}

fn button_point(lp: LPARAM) -> POINT {
    POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    }
}

fn native_button(id: u32, wp: WPARAM) -> winit::event::MouseButton {
    use winit::event::MouseButton;
    match id {
        WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton::Left,
        WM_RBUTTONUP => MouseButton::Right,
        WM_MBUTTONUP => MouseButton::Middle,
        WM_XBUTTONUP => match (wp >> 16) as u16 {
            1 => MouseButton::Back,
            2 => MouseButton::Forward,
            other => MouseButton::Other(other),
        },
        _ => MouseButton::Other(0),
    }
}

// ReleaseCapture synchronously notifies this HWND while winit handles the last
// button-up. It isn't external loss. A transfer to a different HWND still is.
fn lost_capture(same_window: bool, released_to_none: bool, forwarding_up: bool) -> bool {
    !(same_window || released_to_none && forwarding_up)
}

// Save the point before winit can buffer the event. A queued WM_MOUSELEAVE
// can invalidate hover immediately before an otherwise valid left press.
unsafe fn forward_button(
    dispatch: &WindowDispatch,
    hwnd: HWND,
    id: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    use winit::event::ElementState::{Pressed, Released};
    let state = if id == WM_LBUTTONDOWN {
        Pressed
    } else {
        Released
    };
    dispatch
        .button_points
        .borrow_mut()
        .push_back((state, native_button(id, wp), button_point(lp)));
    let previous = dispatch.forwarding_mouse_up.get();
    dispatch
        .forwarding_mouse_up
        .set(previous || state == Released);
    // SAFETY: Called by the HWND subclass with its current message parameters.
    let result = unsafe { DefSubclassProc(hwnd, id, wp, lp) };
    dispatch.forwarding_mouse_up.set(previous);
    result
}

/// Handle `WM_NCHITTEST` for undecorated top resize grips and custom caption buttons.
///
/// # Safety
/// Must be called from the HWND subclass `window_proc` with the current message parameters.
unsafe fn handle_nchittest(
    dispatch: &WindowDispatch,
    hwnd: HWND,
    id: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    // SAFETY: Forwarded directly from the active HWND subclass with valid message parameters.
    let hit = unsafe { DefSubclassProc(hwnd, id, wp, lp) };
    if hit != HTCLIENT as isize {
        return hit;
    }
    let mut point = POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    };
    // SAFETY: `hwnd` is the live subclassed window and `point` is a valid stack `POINT`.
    if unsafe { ScreenToClient(hwnd, &mut point) } == 0 {
        return hit;
    }
    // WM_NCCALCSIZE makes the top grip client area. It must also work
    // during a reentrant restore while the terminal model is borrowed.
    let window = &dispatch.window;
    let dpi = window_dpi(window);
    let mut client = RECT::default();
    // SAFETY: `hwnd` is live, `client` is a valid stack `RECT`, and metrics queries take scalar DPI.
    let in_top_grip = unsafe {
        (0..GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)).contains(&point.y)
            && GetClientRect(hwnd, &mut client) != 0
            && (client.left..client.right).contains(&point.x)
            && point.y < client.bottom
            && !window.is_decorated()
            && window.is_resizable()
            && IsZoomed(hwnd) == 0
            && window.fullscreen().is_none()
    };
    if in_top_grip {
        // SAFETY: Both system metrics queries take only scalar metric IDs and DPI.
        let side = unsafe {
            GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        };
        return if point.x <= side {
            HTTOPLEFT
        } else if point.x >= client.right - side {
            HTTOPRIGHT
        } else {
            HTTOP
        } as isize;
    }
    if let Ok(model) = dispatch.model.try_borrow() {
        let (maximize, caption) = (model.maximize_hit(point), model.caption_hit(point));
        if maximize {
            return HTMAXBUTTON as isize;
        }
        if caption {
            return HTCAPTION as isize;
        }
    }
    hit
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
        trace_webview_pointer(hwnd, id, lp);
        match id {
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP | WM_XBUTTONUP => {
                return forward_button(dispatch, hwnd, id, wp, lp);
            }
            super::notification::CALLBACK => {
                super::notification::callback(hwnd, u32::try_from(lp).unwrap_or_default());
                return 0;
            }
            id if dispatch.taskbar.is_button_created(id) => {
                dispatch.enqueue(WindowEvent::TaskbarButtonCreated);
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
                #[expect(clippy::cast_sign_loss, reason = "scale factor is non-negative")]
                let dpi = (dispatch.window.scale_factor() * 96.).round() as u32;
                if AdjustWindowRectExForDpi(&mut frame, style, 0, 0, dpi) != 0 {
                    let rect = &mut *(lp as *mut RECT);
                    rect.left -= frame.left;
                    rect.right -= frame.right;
                    rect.bottom -= frame.bottom;
                    return 0;
                }
            }
            WM_NCHITTEST => return handle_nchittest(dispatch, hwnd, id, wp, lp),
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
            WM_CAPTURECHANGED
                if lost_capture(
                    lp as HWND == hwnd,
                    lp == 0,
                    dispatch.forwarding_mouse_up.get(),
                ) =>
            {
                dispatch.button_points.borrow_mut().clear();
                let _ = dispatch.proxy.send_event(Wake::PointerCancelled);
            }
            _ => (),
        }
        // Keep winit's key bookkeeping, capture, and leave tracking synchronized.
        DefSubclassProc(hwnd, id, wp, lp)
    }
}

// Query the drive type only for a direct local volume mapping. A SUBST
// target or redirector may otherwise make a native query traverse the network.
fn fixed_disk_mapping(target: &str, drive_type: impl FnOnce() -> u32) -> bool {
    target
        .to_ascii_lowercase()
        .strip_prefix(r"\device\harddiskvolume")
        .is_some_and(|volume| !volume.is_empty() && volume.bytes().all(|b| b.is_ascii_digit()))
        && drive_type() == 3 // DRIVE_FIXED
}

/// Called only for a verified user click. Open each component without
/// following a reparse point, reject network/removable drives and deny
/// replacement for the duration of dispatch.
pub(crate) fn pin_link_document(path: &str) -> Result<Vec<std::fs::File>> {
    use std::{
        fs::File,
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::{Component, Path, Prefix},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetBinaryTypeW, GetDriveTypeW,
        QueryDosDeviceW,
    };
    let path = Path::new(path);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        anyhow::bail!("missing drive");
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        anyhow::bail!("not a drive path");
    };
    ensure!(path.is_absolute(), "not an absolute drive path");
    let disk = [u16::from(drive), u16::from(b':'), 0];
    let mut target = [0u16; 1024];
    // SAFETY: disk is a terminated drive device name and target is writable.
    let length =
        unsafe { QueryDosDeviceW(disk.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
    let end = target.iter().position(|&u| u == 0).unwrap_or(target.len());
    let mut chain: Vec<_> = path.ancestors().collect();
    let root = chain.pop().context("missing drive root")?;
    ensure!(
        length != 0
            && fixed_disk_mapping(&String::from_utf16_lossy(&target[..end]), || {
                // SAFETY: root is a direct, nul-terminated drive root.
                unsafe { GetDriveTypeW(wide(&root.to_string_lossy()).as_ptr()) }
            }),
        "file link is not on a fixed local drive (SUBST or network drives are not supported)"
    );
    let mut files = Vec::with_capacity(chain.len());
    for component in chain.into_iter().rev() {
        let file = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(component)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "file links cannot traverse reparse points"
        );
        ensure!(
            if component == path {
                metadata.is_file()
            } else {
                metadata.is_dir()
            },
            "file link does not identify a document"
        );
        files.push(file);
    }
    let mut binary_type = 0;
    // SAFETY: an absolute path with checked components; out points to a u32.
    let executable =
        unsafe { GetBinaryTypeW(wide(&path.to_string_lossy()).as_ptr(), &mut binary_type) };
    ensure!(executable == 0, "file link points to an executable");
    Ok(files)
}

#[cfg(test)]
mod file_link_tests {
    use super::*;

    #[test]
    fn only_direct_fixed_disk_mappings_allow_a_local_file_query() {
        for mapping in [
            r"\??\C:\folder", // SUBST
            r"\Device\Mup\server\share",
            r"\Device\LanmanRedirector\server\share",
            r"\Device\HarddiskVolume",
            r"\Device\HarddiskVolume2\folder",
            "",
        ] {
            assert!(!fixed_disk_mapping(mapping, || panic!(
                "must not query {mapping}"
            )));
        }
        // Unknown, no root, removable, fixed, network, CD-ROM and RAM disk.
        for kind in 0..=6 {
            assert_eq!(
                fixed_disk_mapping(r"\Device\HarddiskVolume42", || kind),
                kind == 3
            );
        }
    }

    #[test]
    fn document_open_checks_every_path_component_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("documents");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("file.txt");
        std::fs::write(&file, "test").unwrap();
        let path = file.to_str().unwrap();
        assert!(pin_link_document(path).is_ok());
        let disguised = folder.join("executable.txt");
        std::fs::copy(std::env::current_exe().unwrap(), &disguised).unwrap();
        assert!(pin_link_document(disguised.to_str().unwrap()).is_err());
        assert!(pin_link_document(folder.to_str().unwrap()).is_err());
        assert!(pin_link_document(folder.join("missing.txt").to_str().unwrap()).is_err());
        // A junction requires no symlink privilege. It must be rejected even
        // if it names an otherwise permitted local document.
        let link = dir.path().join("junction");
        let output = std::process::Command::new("cmd")
            .current_dir(dir.path())
            .args(["/d", "/c", "mklink", "/J", "junction", "documents"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(pin_link_document(link.join("file.txt").to_str().unwrap()).is_err());
        std::fs::remove_dir(link).unwrap();
    }
}

pub(crate) fn open_link(hwnd: HWND, target: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    // SAFETY: `hwnd` is live and all UTF-16 string pointers remain valid through `ShellExecuteW`.
    unsafe {
        let result = ShellExecuteW(
            hwnd,
            windows_sys::w!("open"),
            wide(target).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
        if result as isize <= 32 {
            MessageBoxW(
                hwnd,
                wide("Windows could not open this link.").as_ptr(),
                windows_sys::w!("laztty"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

impl crate::session_window::AttachedWindow {
    pub(crate) fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) -> Result<()> {
        let hwnd = crate::gui::hwnd(&self.window)?;
        if fullscreen.is_some() {
            // SAFETY: `hwnd` is live and `NON_RUDE_WINDOW` is a static UTF-16 string.
            unsafe { RemovePropW(hwnd, NON_RUDE_WINDOW) };
        } else {
            mark_windowed(hwnd)?;
        }
        self.window.set_fullscreen(fullscreen);
        Ok(())
    }

    pub(crate) fn sync_taskbar_order(&mut self) {
        let Ok(hwnd) = crate::gui::hwnd(&self.window) else {
            return;
        };
        const STACK_ONLY: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        // SAFETY: `hwnd` is live and any returned taskbar HWND is passed only to `SetWindowPos`.
        unsafe {
            let foreground = GetForegroundWindow();
            let taskbar = if self.focused
                && foreground == hwnd
                && IsZoomed(hwnd) != 0
                && IsIconic(hwnd) == 0
                && self.window.fullscreen().is_none()
            {
                auto_hide_taskbar(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)).filter(
                    |&hwnd| GetWindowLongW(hwnd, GWL_EXSTYLE).cast_unsigned() & WS_EX_TOPMOST != 0,
                )
            } else {
                None
            };

            if self.stacked_under_taskbar.is_some() && self.stacked_under_taskbar != taskbar {
                // Return to ordinary stacking as soon as focus or maximize is lost.
                let ordinary = foreground != hwnd
                    && !foreground.is_null()
                    && GetWindowLongW(foreground, GWL_EXSTYLE).cast_unsigned() & WS_EX_TOPMOST == 0;
                let after = if ordinary { foreground } else { HWND_NOTOPMOST };
                if SetWindowPos(hwnd, after, 0, 0, 0, 0, STACK_ONLY) != 0 {
                    self.stacked_under_taskbar = None;
                }
            }
            if let Some(taskbar) = taskbar {
                // Reconcile the order if Explorer is still above ordinary windows
                // but below this one after a monitor or focus change.
                let mut above = GetWindow(taskbar, GW_HWNDPREV);
                while !above.is_null() {
                    if above == hwnd {
                        if SetWindowPos(hwnd, taskbar, 0, 0, 0, 0, STACK_ONLY) != 0 {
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

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn only_the_last_buttons_own_release_is_not_capture_loss() {
        for forwarding in [false, true] {
            assert!(!lost_capture(true, false, forwarding)); // Own HWND retained.
            assert!(lost_capture(false, false, forwarding)); // Other HWND took capture.
        }
        assert!(lost_capture(false, true, false)); // Cancelled independent of button-up.
        assert!(!lost_capture(false, true, true)); // winit's synchronous ReleaseCapture.
    }

    #[test]
    fn native_button_point_keeps_signed_client_coordinates() {
        for (x, y) in [(30i16, 17i16), (-2, 31), (35, -9), (-1, -1)] {
            let lp = (u32::from(y.cast_unsigned()) << 16) | u32::from(x.cast_unsigned());
            let p = button_point(lp as LPARAM);
            assert_eq!((p.x, p.y), (i32::from(x), i32::from(y)));
        }
    }
}
