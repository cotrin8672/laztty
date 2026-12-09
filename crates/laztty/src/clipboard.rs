use clipboard_win::{Clipboard, Getter, Setter, formats::Unicode};
use windows_sys::Win32::Foundation::HWND;

mod read;
mod rich;
pub(crate) use read::{ReadGate, ask as ask_read};
pub(crate) use rich::ClipboardOwner;

pub fn get(hwnd: HWND) -> Option<String> {
    let _clip = Clipboard::new_for(hwnd).ok()?;
    let mut text = String::new();
    Unicode.read_clipboard(&mut text).ok()?;
    Some(text)
}

pub fn set(hwnd: HWND, text: &str) {
    let Ok(_clip) = Clipboard::new_for(hwnd) else {
        return;
    };
    let _ = Unicode.write_clipboard(&text);
}

pub(crate) fn write_from_terminal(hwnd: HWND, text: &str) {
    if text.is_empty() {
        if let Ok(_clip) = Clipboard::new_for(hwnd) {
            let _ = clipboard_win::raw::empty();
        }
    } else {
        set(hwnd, text);
    }
}
