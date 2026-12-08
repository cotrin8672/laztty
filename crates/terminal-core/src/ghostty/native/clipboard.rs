use super::{Effects, NativeTerminal, check};
use crate::{
    ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat,
    clipboard::{ClipboardCommand, password},
    control_strings::MAX_CLIPBOARD_BYTES,
};
use anyhow::{Result, ensure};
use ghostty_vt_rs_sys as vt;
use std::{ffi::c_void, ptr, slice, str, sync::Arc};

#[cfg(test)]
mod tests;

const _: vt::TerminalClipboardWriteFn = Some(clipboard_write);
const _: vt::TerminalClipboardWriteFn = Some(kitty_write);
const _: vt::TerminalClipboardReadFn = Some(kitty_read);

pub(super) struct PasteSnapshot {
    password: Vec<u8>,
    contents: Vec<ClipboardData>,
}

impl NativeTerminal {
    pub(in crate::ghostty) fn install_clipboard(
        &mut self,
        backend: Arc<dyn ClipboardBackend>,
    ) -> Result<()> {
        ensure!(
            self.effects().clipboard_backend.set(backend).is_ok(),
            "clipboard backend already installed"
        );
        check(
            self.set_clipboard_read(true),
            "install clipboard read callback",
        )
    }

    pub(in crate::ghostty) fn begin_clipboard(&mut self, command: ClipboardCommand) {
        let callback = match command {
            ClipboardCommand::LegacyWrite => clipboard_write as *const c_void,
            ClipboardCommand::Kitty(_) if self.effects().clipboard_backend.get().is_some() => {
                kitty_write as *const c_void
            }
            ClipboardCommand::LegacyRead => {
                self.set_clipboard_read(false);
                ptr::null()
            }
            _ => ptr::null(),
        };
        self.effects().clipboard_command.replace(Some(command));
        self.set_clipboard_write(callback);
    }

    pub(in crate::ghostty) fn end_clipboard(&mut self) -> Option<String> {
        if matches!(
            self.effects().clipboard_command.take(),
            Some(ClipboardCommand::LegacyRead)
        ) && self.effects().clipboard_backend.get().is_some()
        {
            self.set_clipboard_read(true);
        }
        self.set_clipboard_write(ptr::null());
        self.effects().clipboard_write.take()
    }

    fn set_clipboard_write(&mut self, callback: *const c_void) {
        // SAFETY: CLIPBOARD_WRITE takes the corresponding function pointer or NULL.
        unsafe {
            vt::ghostty_terminal_set(self.raw(), vt::TerminalOption::CLIPBOARD_WRITE, callback)
        };
    }

    fn set_clipboard_read(&mut self, enabled: bool) -> vt::Result::Type {
        let callback = if enabled {
            kitty_read as *const c_void
        } else {
            ptr::null()
        };
        // SAFETY: CLIPBOARD_READ takes the corresponding function pointer or NULL.
        unsafe {
            vt::ghostty_terminal_set(self.raw(), vt::TerminalOption::CLIPBOARD_READ, callback)
        }
    }

    pub(in crate::ghostty) fn clipboard_paste_events(&self) -> bool {
        self.effects().clipboard_backend.get().is_some() && self.mode(5522)
    }

    pub(in crate::ghostty) fn announce_clipboard(
        &mut self,
        contents: &[ClipboardData],
    ) -> Result<()> {
        let mimes: Vec<_> = contents
            .iter()
            .map(|item| native_string(item.mime.as_bytes()))
            .collect();
        let request = vt::Paste {
            size: size_of::<vt::Paste>(),
            location: vt::ClipboardLocation::STANDARD,
            source: vt::PasteSource::CLIPBOARD,
            mimes: mimes.as_ptr(),
            mimes_len: mimes.len(),
            reader: vt::MimeReader {
                read: Some(no_text_reader),
                userdata: ptr::null_mut(),
            },
            allow_unsafe: false,
        };
        // SAFETY: The MIME strings and their array are borrowed for this call.
        // The caller checked mode 5522 under the pane lock. A paste event
        // enumerates its types without calling the reader.
        check(
            unsafe { vt::ghostty_terminal_paste(self.raw(), &request, ptr::null_mut()) },
            "announce clipboard formats",
        )
    }

    pub(in crate::ghostty) fn remember_paste(
        &mut self,
        reply: &[u8],
        contents: Vec<ClipboardData>,
    ) {
        // Match the password Ghostty actually granted to the snapshot from
        // this paste. Older passwords must never see a newer clipboard.
        let snapshot = reply
            .strip_prefix(b"\x1b]5522;")
            .and_then(|reply| reply.split(|&byte| byte == 0x1b).next())
            .and_then(password)
            .map(|password| PasteSnapshot {
                password: password.to_vec(),
                contents,
            });
        self.effects().paste.replace(snapshot);
    }
}

unsafe extern "C" fn no_text_reader(_: *mut c_void, _: vt::String, _: vt::Writer) -> bool {
    false
}

fn native_string(bytes: &[u8]) -> vt::String {
    vt::String {
        ptr: bytes.as_ptr(),
        len: bytes.len(),
    }
}

/// # Safety
/// The C request must keep the array and its contents live for the borrow.
unsafe fn borrowed_array<'a, T>(ptr: *const T, len: usize) -> Option<&'a [T]> {
    if len == 0 {
        Some(&[])
    } else if ptr.is_null() || len > isize::MAX as usize / size_of::<T>() {
        None
    } else {
        Some(unsafe { slice::from_raw_parts(ptr, len) })
    }
}

unsafe extern "C" fn kitty_write(
    _: vt::Terminal,
    userdata: *mut c_void,
    request: *const vt::ClipboardWrite,
) {
    // SAFETY: These pointers are owned by the live terminal for this callback.
    let (Some(effects), Some(write)) = (unsafe { userdata.cast::<Effects>().as_ref() }, unsafe {
        request.as_ref()
    }) else {
        return;
    };
    let Some(reply) = write.reply else { return };
    let status = if write.location == vt::ClipboardLocation::STANDARD
        && let Some(backend) = effects.clipboard_backend.get()
    {
        // SAFETY: The C write and every referenced representation remain live
        // until we return, including while the backend borrows the bytes.
        let result = unsafe { write_representations(backend.as_ref(), write) };
        match result {
            Ok(()) => vt::ClipboardWriteResult::SUCCESS,
            Err(ClipboardError::Unsupported) => vt::ClipboardWriteResult::UNSUPPORTED,
            Err(ClipboardError::Busy) => vt::ClipboardWriteResult::BUSY,
            Err(ClipboardError::InvalidData) => vt::ClipboardWriteResult::INVALID_DATA,
            Err(ClipboardError::Io) => vt::ClipboardWriteResult::IO_ERROR,
        }
    } else {
        vt::ClipboardWriteResult::UNSUPPORTED
    };
    // SAFETY: Ghostty borrows this sized reply only synchronously.
    unsafe {
        reply(
            request,
            &vt::ClipboardWriteReply {
                size: size_of::<vt::ClipboardWriteReply>(),
                result: status,
                remember: false,
            },
        )
    };
}

unsafe fn write_representations(
    backend: &dyn ClipboardBackend,
    write: &vt::ClipboardWrite,
) -> Result<(), ClipboardError> {
    let mut contents = Vec::new();
    for item in unsafe { borrowed_array(write.contents, write.contents_len) }
        .ok_or(ClipboardError::InvalidData)?
    {
        let mime = unsafe { borrowed_array(item.mime.ptr, item.mime.len) }
            .ok_or(ClipboardError::InvalidData)?;
        let bytes = unsafe { borrowed_array(item.data.ptr, item.data.len) }
            .ok_or(ClipboardError::InvalidData)?;
        let mime = str::from_utf8(mime).map_err(|_| ClipboardError::InvalidData)?;
        contents.push(ClipboardFormat { mime, bytes });
    }
    backend.write(&contents)
}

unsafe extern "C" fn kitty_read(
    _: vt::Terminal,
    userdata: *mut c_void,
    request: *const vt::ClipboardRead,
) {
    // SAFETY: Both pointers and the referenced MIME list are live in this callback.
    let (Some(effects), Some(read)) = (unsafe { userdata.cast::<Effects>().as_ref() }, unsafe {
        request.as_ref()
    }) else {
        return;
    };
    let Some(reply) = read.reply else { return };
    let command = effects.clipboard_command.borrow();
    let Some(ClipboardCommand::Kitty(password)) = command.as_ref() else {
        return;
    };
    let Some(backend) = effects.clipboard_backend.get() else {
        return;
    };
    let mut contents = Vec::new();
    let mut available = Vec::new();
    let mut snapshot = effects.paste.borrow_mut();
    let mut status = vt::ClipboardReadResult::DENIED;
    if read.location != vt::ClipboardLocation::STANDARD {
        status = vt::ClipboardReadResult::UNSUPPORTED;
    } else if read.list && read.mimes_len == 0 {
        available.extend(
            backend
                .formats()
                .into_iter()
                .map(|mime| native_string(mime.as_bytes())),
        );
        status = vt::ClipboardReadResult::SUCCESS;
    } else if read.granted
        && let Some(paste) = snapshot.as_ref()
        && password.as_deref() == Some(paste.password.as_slice())
        && let Some(requested) = unsafe { borrowed_array(read.mimes, read.mimes_len) }
    {
        if read.list {
            available.extend(
                paste
                    .contents
                    .iter()
                    .map(|item| native_string(item.mime.as_bytes())),
            );
        }
        for mime in requested {
            let Some(mime) = (unsafe { borrowed_array(mime.ptr, mime.len) }) else {
                continue;
            };
            if let Some(item) = paste
                .contents
                .iter()
                .find(|item| item.mime.as_bytes() == mime)
            {
                contents.push(vt::ClipboardContent {
                    mime: native_string(item.mime.as_bytes()),
                    data: native_string(&item.bytes),
                });
            }
        }
        status = vt::ClipboardReadResult::SUCCESS;
    }
    // SAFETY: The arrays and snapshot remain borrowed until this reply returns.
    unsafe {
        reply(
            request,
            &vt::ClipboardReadReply {
                size: size_of::<vt::ClipboardReadReply>(),
                result: status,
                contents: contents.as_ptr(),
                contents_len: contents.len(),
                available: available.as_ptr(),
                available_len: available.len(),
                remember: false,
            },
        )
    };
    if status == vt::ClipboardReadResult::SUCCESS && read.mimes_len != 0 {
        snapshot.take();
    }
}

unsafe extern "C" fn clipboard_write(
    _terminal: vt::Terminal,
    userdata: *mut c_void,
    request: *const vt::ClipboardWrite,
) {
    // SAFETY: Ghostty borrows the request for this call and userdata points to
    // the terminal's live Effects. Neither reference leaves the callback.
    let (Some(effects), Some(write)) = (unsafe { userdata.cast::<Effects>().as_ref() }, unsafe {
        request.as_ref()
    }) else {
        return;
    };
    if write.location != vt::ClipboardLocation::STANDARD {
        return;
    }

    let text = match write.contents_len {
        0 => String::new(),
        1 => {
            // SAFETY: A single representation and its bytes are borrowed
            // through the callback, which copies them before it returns.
            let Some(content) = (unsafe { write.contents.as_ref() }) else {
                return;
            };
            let data = content.data;
            if data.ptr.is_null() || !(1..=MAX_CLIPBOARD_BYTES).contains(&data.len) {
                return;
            }
            let bytes = unsafe { slice::from_raw_parts(data.ptr, data.len) };
            let Ok(text) = str::from_utf8(bytes) else {
                return;
            };
            if text.contains('\0') {
                return;
            }
            text.to_owned()
        }
        _ => return,
    };
    if let Some(backend) = effects.clipboard_backend.get() {
        let content = ClipboardFormat {
            mime: "text/plain",
            bytes: text.as_bytes(),
        };
        let contents = if text.is_empty() {
            &[][..]
        } else {
            std::slice::from_ref(&content)
        };
        if backend.write(contents).is_err() {
            return;
        }
    } else {
        effects.clipboard_write.set(Some(text));
    }
    if let Some(reply) = write.reply {
        // SAFETY: Both structs are live and the reply is synchronous. This
        // callback is only enabled for OSC 52, which discards the status.
        unsafe {
            reply(
                request,
                &vt::ClipboardWriteReply {
                    size: size_of::<vt::ClipboardWriteReply>(),
                    result: vt::ClipboardWriteResult::SUCCESS,
                    remember: false,
                },
            )
        };
    }
}
