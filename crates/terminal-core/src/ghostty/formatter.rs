use super::{Terminal, grid::GridSpace, selection::SelectionSnapshot};
use ghostty_vt_rs_sys as vt;
use std::{
    mem::MaybeUninit,
    ptr::{NonNull, from_ref, null, null_mut},
};

struct Formatter<'terminal> {
    handle: NonNull<vt::FormatterImpl>,
    // libghostty-vt stores a borrowed terminal in the formatter.
    terminal: &'terminal Terminal,
}

impl<'terminal> Formatter<'terminal> {
    fn new(terminal: &'terminal Terminal) -> Option<Self> {
        let mut handle = null_mut();
        // SAFETY: The default allocator is valid. The terminal remains
        // borrowed until the formatter is freed.
        let status =
            unsafe { vt::ghostty_formatter_terminal_new(null(), &mut handle, terminal.handle()) };
        (status == vt::Result::SUCCESS).then_some(())?;
        Some(Self {
            handle: NonNull::new(handle)?,
            terminal,
        })
    }

    fn selection(&self, selection: &SelectionSnapshot<'_>) -> Option<()> {
        // SAFETY: The snapshot belongs to this terminal and the shared
        // borrows keep its grid immutable until the formatter is freed.
        let selection = unsafe { selection.native_for(self.terminal) }?;
        let unwrap = !selection.rectangle;
        let handle = self.handle.as_ptr();
        // SAFETY: SELECTION and UNWRAP copy these ABI-typed inputs.
        unsafe {
            (vt::ghostty_formatter_set(
                handle,
                vt::FormatterOption::SELECTION,
                from_ref(selection).cast(),
            ) == vt::Result::SUCCESS
                && vt::ghostty_formatter_set(
                    handle,
                    vt::FormatterOption::UNWRAP,
                    from_ref(&unwrap).cast(),
                ) == vt::Result::SUCCESS)
                .then_some(())
        }
    }

    fn scrolling_region(&self) -> Option<()> {
        // Limit formatting to one cell and ask for the native margin state.
        let cell = self.terminal.grid_ref(GridSpace::Active, 0, 0)?;
        // SAFETY: This formatter holds the shared borrow of the same terminal.
        let cell = unsafe { cell.native_for(self.terminal) }?;
        let selection = vt::Selection {
            start: cell,
            end: cell,
            rectangle: false,
        };
        let emit: vt::FormatterFormat::Type = vt::FormatterFormat::VT;
        let extras: vt::FormatterExtras = vt::FORMATTER_EXTRA_SCROLLING_REGION;
        let handle = self.handle.as_ptr();
        // SAFETY: EMIT, EXTRAS and SELECTION copy the corresponding ABI types.
        unsafe {
            (vt::ghostty_formatter_set(handle, vt::FormatterOption::EMIT, from_ref(&emit).cast())
                == vt::Result::SUCCESS
                && vt::ghostty_formatter_set(
                    handle,
                    vt::FormatterOption::EXTRAS,
                    from_ref(&extras).cast(),
                ) == vt::Result::SUCCESS
                && vt::ghostty_formatter_set(
                    handle,
                    vt::FormatterOption::SELECTION,
                    from_ref(&selection).cast(),
                ) == vt::Result::SUCCESS)
                .then_some(())
        }
    }

    fn write_into(&self, output: &mut [MaybeUninit<u8>]) -> (vt::Result::Type, usize) {
        let mut written = 0;
        let buffer = if output.is_empty() {
            null_mut()
        } else {
            output.as_mut_ptr().cast()
        };
        // SAFETY: The provided buffer is writable for its stated capacity.
        // Passing NULL with capacity zero queries the required size.
        let status = unsafe {
            vt::ghostty_formatter_format_buf(
                self.handle.as_ptr(),
                buffer,
                output.len(),
                &mut written,
            )
        };
        (status, written)
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(256).ok()?;
        let (mut status, mut written) = self.write_into(bytes.spare_capacity_mut());
        if status == vt::Result::OUT_OF_SPACE && written > bytes.capacity() {
            bytes.try_reserve_exact(written).ok()?;
            (status, written) = self.write_into(bytes.spare_capacity_mut());
        }
        if status != vt::Result::SUCCESS || written > bytes.capacity() {
            return None;
        }
        // SAFETY: On success the formatter initialized exactly `written`
        // bytes, and the count was checked against the buffer capacity.
        unsafe { bytes.set_len(written) };
        Some(bytes)
    }
}

impl Drop for Formatter<'_> {
    fn drop(&mut self) {
        // SAFETY: This owner frees its formatter once, before releasing its
        // borrow of the terminal.
        unsafe { vt::ghostty_formatter_free(self.handle.as_ptr()) };
    }
}

impl Terminal {
    pub(super) fn selection_bytes(&self, selection: &SelectionSnapshot<'_>) -> Option<Vec<u8>> {
        let formatter = Formatter::new(self)?;
        formatter.selection(selection)?;
        formatter.bytes()
    }

    pub(super) fn scrolling_region_bytes(&self) -> Option<Vec<u8>> {
        let formatter = Formatter::new(self)?;
        formatter.scrolling_region()?;
        formatter.bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SelectionKind, Size};

    #[test]
    fn formatter_retries_with_the_required_utf8_byte_length() {
        let mut terminal = Terminal::new(Size::new(180, 3).unwrap()).unwrap();
        let text = "é".repeat(160);
        terminal.write(text.as_bytes());
        terminal.selection_start(0, 0, false, SelectionKind::Simple);
        terminal.selection_extend(159, 0, true);
        let selection = terminal.native_selection().unwrap();
        let formatter = Formatter::new(&terminal).unwrap();
        formatter.selection(&selection).unwrap();

        for buffer in [&mut [][..], &mut [MaybeUninit::uninit(); 16][..]] {
            assert_eq!(
                formatter.write_into(buffer),
                (vt::Result::OUT_OF_SPACE, text.len())
            );
        }
        assert_eq!(formatter.bytes().as_deref(), Some(text.as_bytes()));
    }

    #[test]
    fn formatter_accepts_empty_output_and_rejects_a_foreign_selection() {
        let size = Size::new(10, 3).unwrap();
        let mut terminal = Terminal::new(size).unwrap();
        terminal.selection_start(0, 0, false, SelectionKind::Simple);
        terminal.selection_extend(0, 0, true);
        let selection = terminal.native_selection().unwrap();
        let formatter = Formatter::new(&terminal).unwrap();
        formatter.selection(&selection).unwrap();
        assert_eq!(formatter.write_into(&mut []), (vt::Result::SUCCESS, 0));
        assert_eq!(formatter.bytes(), Some(Vec::new()));

        let other = Terminal::new(size).unwrap();
        let formatter = Formatter::new(&other).unwrap();
        assert!(formatter.selection(&selection).is_none());
    }
}
