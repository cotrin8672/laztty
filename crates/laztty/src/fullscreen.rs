use windows_sys::Win32::{Foundation::HWND, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

/// Save the restore rectangle *and* maximized state before removing the frame.
/// Fullscreen uses rcMonitor; native maximize continues to use rcWork.
pub struct Fullscreen(WINDOWPLACEMENT);

impl Fullscreen {
    pub fn enter(hwnd: HWND) -> Option<Self> {
        unsafe {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..std::mem::zeroed()
            };
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..std::mem::zeroed()
            };
            if GetWindowPlacement(hwnd, &mut placement) == 0
                || GetMonitorInfoW(monitor, &mut info) == 0
            {
                return None;
            }
            let rect = info.rcMonitor;
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                ((style & !(WS_OVERLAPPEDWINDOW | WS_MAXIMIZE | WS_MINIMIZE)) | WS_POPUP) as i32,
            );
            if SetWindowPos(
                hwnd,
                HWND_TOP,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            ) == 0
            {
                SetWindowLongW(hwnd, GWL_STYLE, style as i32);
                SetWindowPlacement(hwnd, &placement);
                return None;
            }
            Some(Self(placement))
        }
    }
    pub fn restore(self, hwnd: HWND, style: u32) {
        unsafe {
            let current = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                ((current & !(WS_POPUP | WS_OVERLAPPEDWINDOW)) | style) as i32,
            );
            SetWindowPlacement(hwnd, &self.0);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOZORDER | SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}
