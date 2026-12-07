use super::{KITTY_IMAGE_LIMIT_BYTES, NativeTerminal};
use crate::ghostty::writer::collect_bytes;
use ghostty_vt_rs_sys as vt;
use std::ptr::from_mut;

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

        // SAFETY: The terminal and buffer stay live throughout the synchronous encode.
        unsafe {
            collect_bytes(expected, MAX_BYTES, |writer| {
                vt::ghostty_snapshot_encode(self.raw(), writer)
            })
        }
    }
}
