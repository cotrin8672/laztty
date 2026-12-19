//! Window-independent Win32 text clipboard operations shared by both endpoints.
#[cfg(feature = "client")]
use clipboard_win::Setter;
use clipboard_win::{Clipboard, Getter, formats::Unicode};
use windows_sys::Win32::Foundation::HWND;

pub fn get(hwnd: HWND) -> Option<String> {
    let _clip = Clipboard::new_for(hwnd).ok()?;
    let mut text = String::new();
    Unicode.read_clipboard(&mut text).ok()?;
    Some(text)
}

#[cfg(feature = "client")]
pub fn set(hwnd: HWND, text: &str) {
    let Ok(_clip) = Clipboard::new_for(hwnd) else {
        return;
    };
    let _ = Unicode.write_clipboard(&text);
}

#[cfg(feature = "client")]
pub(crate) fn write_from_terminal(hwnd: HWND, text: &str) {
    if text.is_empty() {
        if let Ok(_clip) = Clipboard::new_for(hwnd) {
            let _ = clipboard_win::raw::empty();
        }
    } else {
        set(hwnd, text);
    }
}
