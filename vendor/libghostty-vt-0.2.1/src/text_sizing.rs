//! Typed access to laztty's OSC 66 extension to libghostty-vt.

use crate::{Terminal, grid_ref::GridRef, screen::Row};

/// Whether the linked library exposes the OSC 66 extension.
pub const AVAILABLE: bool = cfg!(ghostty_text_sizing);

/// Borrowed metadata for an occupied cell of an OSC 66 text block.
#[derive(Clone, Copy, Debug)]
pub struct SizedCell<'a> {
    /// The full text of the block, irrespective of its current clipping.
    pub text: &'a str,
    /// The full block size in columns and rows.
    pub size: [u8; 2],
    /// This cell's column and row within the block.
    pub offset: [u8; 2],
    /// Fractional scale numerator and denominator.
    pub fraction: [u8; 2],
    /// Horizontal and vertical alignment as defined by OSC 66.
    pub align: [u8; 2],
    /// Occupied columns in the anchor row, or zero on continuation cells.
    pub text_span: u8,
}

#[cfg(ghostty_text_sizing)]
mod native {
    use super::RawSizedText;
    use crate::ffi;

    unsafe extern "C" {
        pub(super) fn ghostty_terminal_set_text_sizing(terminal: ffi::Terminal, enabled: bool);
        pub(super) fn ghostty_terminal_used_text_sizing(terminal: ffi::Terminal) -> bool;
        pub(super) fn ghostty_grid_ref_sized_text(
            reference: *const ffi::GridRef,
            output: *mut RawSizedText,
        ) -> ffi::Result::Type;
        pub(super) fn ghostty_row_has_sized_text(row: ffi::Row) -> bool;
    }
}

// Kept public for the comparison against the C header in laztty's ABI test.
#[doc(hidden)]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RawSizedText {
    pub text: *const u8,
    pub len: usize,
    pub cols: u8,
    pub rows: u8,
    pub x: u8,
    pub y: u8,
    pub numerator: u8,
    pub denominator: u8,
    pub valign: u8,
    pub halign: u8,
    pub text_span: u8,
}

impl Terminal<'_> {
    /// Enable or disable OSC 66 parsing for this terminal.
    pub fn set_text_sizing(&mut self, enabled: bool) {
        #[cfg(ghostty_text_sizing)]
        // SAFETY: The live terminal is exclusively borrowed for this call.
        unsafe {
            native::ghostty_terminal_set_text_sizing(self.inner.as_raw(), enabled);
        }
        #[cfg(not(ghostty_text_sizing))]
        let _ = enabled;
    }

    /// Whether the terminal has stored any OSC 66 text.
    #[must_use]
    pub fn used_text_sizing(&self) -> bool {
        #[cfg(ghostty_text_sizing)]
        // SAFETY: The live terminal is borrowed and the query does not mutate it.
        unsafe {
            native::ghostty_terminal_used_text_sizing(self.inner.as_raw())
        }
        #[cfg(not(ghostty_text_sizing))]
        false
    }
}

impl<'terminal> GridRef<'terminal> {
    /// Return the cell's OSC 66 metadata if the cell belongs to a text block.
    #[must_use]
    pub fn sized_text(&self) -> Option<SizedCell<'terminal>> {
        #[cfg(ghostty_text_sizing)]
        {
            let mut raw = std::mem::MaybeUninit::uninit();
            // SAFETY: The grid reference borrows the terminal. C initializes
            // every field of the result on success.
            let raw = unsafe {
                crate::error::from_result(native::ghostty_grid_ref_sized_text(
                    &raw const self.inner,
                    raw.as_mut_ptr(),
                ))
                .ok()?;
                raw.assume_init()
            };
            let text = if raw.len == 0 {
                ""
            } else {
                if raw.text.is_null() || raw.len > isize::MAX as usize {
                    return None;
                }
                // SAFETY: The header grants access to len bytes until the next
                // terminal mutation, which the grid reference's borrow prevents.
                let bytes = unsafe { std::slice::from_raw_parts(raw.text, raw.len) };
                std::str::from_utf8(bytes).ok()?
            };
            Some(SizedCell {
                text,
                size: [raw.cols, raw.rows],
                offset: [raw.x, raw.y],
                fraction: [raw.numerator, raw.denominator],
                align: [raw.halign, raw.valign],
                text_span: raw.text_span,
            })
        }
        #[cfg(not(ghostty_text_sizing))]
        None
    }
}

impl Row {
    /// Whether the row contains any occupied OSC 66 cells.
    #[must_use]
    pub fn has_sized_text(self) -> bool {
        #[cfg(ghostty_text_sizing)]
        // SAFETY: The C function decodes the bits of this row value.
        unsafe {
            native::ghostty_row_has_sized_text(self.0)
        }
        #[cfg(not(ghostty_text_sizing))]
        false
    }
}
