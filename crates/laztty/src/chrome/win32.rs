//! Win32 helpers for window chrome pointer queries and caption button actions.
use super::WindowButton;
use rune_window::window::Window;
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_CLOSE},
};

/// The pointer in client coordinates, read directly from Windows.
pub(crate) fn cursor_in_client(hwnd: HWND) -> Option<POINT> {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a valid out-pointer and `hwnd` is the live window handle.
    unsafe { GetCursorPos(&mut point) != 0 && ScreenToClient(hwnd, &mut point) != 0 }
        .then_some(point)
}

/// Run a window button. Close goes through `WM_CLOSE`, the same graceful
/// path as Alt+F4 and the taskbar.
pub(crate) fn press_window_button(window: &Window, hwnd: HWND, button: WindowButton) {
    match button {
        WindowButton::Minimize => window.set_minimized(true),
        WindowButton::Maximize => window.set_maximized(!window.is_maximized()),
        WindowButton::Close => {
            // SAFETY: `hwnd` is the live window handle; posting `WM_CLOSE` requires no payload pointers.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
    }
}
