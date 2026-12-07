use clipboard_win::{
    Clipboard, Getter,
    formats::{CF_UNICODETEXT, Html, RawData, Unicode},
    options::NoClear,
    raw,
};
use laztty_core::{ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat};
use std::{os::windows::ffi::OsStrExt, ptr::null_mut, sync::mpsc, thread};
use windows_sys::{
    Win32::{
        Foundation::HWND,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
            PostMessageW, WM_CLOSE,
        },
    },
    w,
};

const TEXT: &str = "text/plain";
const HTML: &str = "text/html";
const PNG: &str = "image/png";
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// The parser can write to the clipboard while holding the pane lock.
/// The owner window must pump messages independently of the terminal UI.
pub(crate) struct ClipboardOwner(usize);

impl ClipboardOwner {
    pub(crate) fn start() -> Option<Self> {
        let (send, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("clipboard owner".into())
            .spawn(move || {
                // SAFETY: The window and its message loop live on this thread.
                unsafe {
                    let hwnd = CreateWindowExW(
                        0,
                        w!("STATIC"),
                        w!("laztty clipboard"),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    );
                    if send.send(hwnd as usize).is_ok() && !hwnd.is_null() {
                        let mut message = MSG::default();
                        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                            if message.hwnd == hwnd && message.message == WM_CLOSE {
                                break;
                            }
                            DispatchMessageW(&message);
                        }
                    }
                    if !hwnd.is_null() {
                        DestroyWindow(hwnd);
                    }
                }
            })
            .ok()?;
        let hwnd = receive.recv().ok()?;
        (hwnd != 0).then_some(Self(hwnd))
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.0 as HWND
    }

    pub(crate) fn snapshot(&self) -> Vec<ClipboardData> {
        let Ok(_clipboard) = Clipboard::new_for(self.hwnd()) else {
            return Vec::new();
        };
        let mut remaining = MAX_BYTES;
        let mut contents = Vec::new();
        for (mime, format) in formats() {
            if !raw::is_format_avail(format)
                || raw::size(format).is_none_or(|size| size.get() > remaining)
            {
                continue;
            }
            let mut bytes = Vec::new();
            let read = match mime {
                TEXT => Unicode.read_clipboard(&mut bytes),
                HTML => raw::get_html(format, &mut bytes),
                _ => RawData(format).read_clipboard(&mut bytes),
            };
            if read.is_ok() && bytes.len() <= remaining {
                remaining -= bytes.len();
                contents.push(ClipboardData { mime, bytes });
            }
        }
        contents
    }
}

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        // SAFETY: The owner window processes WM_CLOSE on its own thread.
        unsafe { PostMessageW(self.hwnd(), WM_CLOSE, 0, 0) };
    }
}

impl ClipboardBackend for ClipboardOwner {
    fn supports_kitty(&self) -> bool {
        // portable-pty has already opened the PTY. In the tested system
        // ConPTY the OSC 5522 reply is swallowed on the way to the child.
        let Ok(executable) = std::env::current_exe() else {
            return false;
        };
        let dll = executable.with_file_name("conpty.dll");
        let path: Vec<_> = dll.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: GetModuleHandleW reads a terminated string and does not load a DLL.
        unsafe { !GetModuleHandleW(path.as_ptr()).is_null() }
    }

    fn formats(&self) -> Vec<&'static str> {
        formats()
            .filter_map(|(mime, id)| raw::is_format_avail(id).then_some(mime))
            .collect()
    }

    fn write(&self, contents: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError> {
        let formats: Vec<_> = formats().collect();
        let mut entries = Vec::with_capacity(formats.len());
        for item in contents {
            let mime = if item.mime.eq_ignore_ascii_case("text/plain;charset=utf-8") {
                TEXT
            } else {
                item.mime
            };
            let &(mime, id) = formats
                .iter()
                .find(|(supported, _)| supported.eq_ignore_ascii_case(mime))
                .ok_or(ClipboardError::Unsupported)?;
            if let Some((_, previous, _)) = entries.iter().find(|(present, _, _)| *present == id) {
                if *previous != item.bytes {
                    return Err(ClipboardError::InvalidData);
                }
                continue;
            }
            let format = match mime {
                TEXT | HTML => {
                    let text =
                        std::str::from_utf8(item.bytes).map_err(|_| ClipboardError::InvalidData)?;
                    if text.contains('\0') {
                        return Err(ClipboardError::InvalidData);
                    }
                    if mime == TEXT {
                        WindowsFormat::Text(text)
                    } else {
                        WindowsFormat::Html(text)
                    }
                }
                _ if item.bytes.starts_with(b"\x89PNG\r\n\x1a\n") => WindowsFormat::Png(item.bytes),
                _ => return Err(ClipboardError::InvalidData),
            };
            entries.push((id, item.bytes, format));
        }
        let _clipboard = Clipboard::new_for(self.hwnd()).map_err(|_| ClipboardError::Busy)?;
        raw::empty().map_err(|_| ClipboardError::Io)?;
        for (id, _, format) in entries {
            let result = match format {
                WindowsFormat::Text(text) => raw::set_string_with(text, NoClear),
                WindowsFormat::Html(text) => raw::set_html_with(id, text, NoClear),
                WindowsFormat::Png(bytes) => raw::set_without_clear(id, bytes),
            };
            if result.is_err() {
                // Readers can only open the clipboard after the entire write.
                let _ = raw::empty();
                return Err(ClipboardError::Io);
            }
        }
        Ok(())
    }
}

enum WindowsFormat<'a> {
    Text(&'a str),
    Html(&'a str),
    Png(&'a [u8]),
}

fn formats() -> impl Iterator<Item = (&'static str, u32)> {
    [
        (TEXT, Some(CF_UNICODETEXT)),
        (HTML, Html::new().map(|format| format.code())),
        (PNG, raw::register_format("PNG").map(|format| format.get())),
    ]
    .into_iter()
    .filter_map(|(mime, id)| id.map(|id| (mime, id)))
}
