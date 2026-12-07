use super::{KITTY_IMAGE_LIMIT_BYTES, NativeTerminal};
use ghostty_vt_rs_sys as vt;
use std::{ffi::c_void, ptr::from_mut, slice};

// The native writer includes both screens and auxiliary state. Keep its
// Rust buffer bounded and use the render projection if more space is needed.
const MAX_BYTES: usize = 32 * 1024 * 1024;

impl NativeTerminal {
    pub(in crate::ghostty) fn capture_snapshot(&self, expected: usize) -> Option<Vec<u8>> {
        // Ghostty builds image records before invoking the writer. Skip the
        // encode if images can be retained. Setting the option applies to both
        // screens, and a newly created alternate inherits the primary limit.
        if KITTY_IMAGE_LIMIT_BYTES != 0 {
            return None;
        }
        let mut image_limit = 0u64;
        // SAFETY: KITTY_IMAGE_STORAGE_LIMIT writes a uint64_t through its out pointer.
        let status = unsafe {
            vt::ghostty_terminal_get(
                self.raw(),
                vt::TerminalData::KITTY_IMAGE_STORAGE_LIMIT,
                from_mut(&mut image_limit).cast(),
            )
        };
        match status {
            vt::Result::SUCCESS if image_limit == 0 => {}
            vt::Result::UNSUPPORTED => {} // Kitty graphics are disabled at build time.
            _ => return None,
        }

        let mut bytes = Vec::new();
        bytes.try_reserve_exact(expected.min(MAX_BYTES)).ok()?;
        let writer = vt::Writer {
            write: Some(write_snapshot),
            userdata: from_mut(&mut bytes).cast(),
        };
        // SAFETY: The terminal and buffer stay live throughout the synchronous encode.
        let status = unsafe { vt::ghostty_snapshot_encode(self.raw(), writer) };
        (status == vt::Result::SUCCESS).then_some(bytes)
    }
}

unsafe extern "C" fn write_snapshot(context: *mut c_void, data: *const u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    // SAFETY: capture_snapshot supplies the unique buffer for the full call.
    let bytes = unsafe { &mut *context.cast::<Vec<u8>>() };
    if len > MAX_BYTES - bytes.len() {
        return false;
    }
    let required = bytes.len() + len;
    if required > bytes.capacity() {
        let target = (2 * bytes.capacity()).max(required).min(MAX_BYTES);
        if bytes.try_reserve_exact(target - bytes.len()).is_err() {
            return false;
        }
    }
    // SAFETY: The writer contract provides readable source bytes for this call.
    bytes.extend_from_slice(unsafe { slice::from_raw_parts(data, len) });
    true
}
