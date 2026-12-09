use crate::{GridSpace, Terminal, selection::SelectionSnapshot, writer::collect_bytes};
use ghostty_vt_rs_sys as vt;
use std::ptr::{NonNull, from_ref, null, null_mut};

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
            unsafe { vt::ghostty_formatter_terminal_new(null(), &mut handle, terminal.raw()) };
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

    fn bytes(&self) -> Option<Vec<u8>> {
        // SAFETY: The formatter and terminal stay live during this synchronous write.
        unsafe {
            collect_bytes(0, isize::MAX as usize, |writer| {
                vt::ghostty_formatter_format(self.handle.as_ptr(), writer)
            })
        }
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
    pub fn selection_bytes(&self, selection: &SelectionSnapshot<'_>) -> Option<Vec<u8>> {
        let formatter = Formatter::new(self)?;
        formatter.selection(selection)?;
        formatter.bytes()
    }

    pub fn scrolling_region_bytes(&self) -> Option<Vec<u8>> {
        let formatter = Formatter::new(self)?;
        formatter.scrolling_region()?;
        formatter.bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GridPoint, SelectionRange};

    #[test]
    fn formatter_streams_a_selection_larger_than_the_native_buffer() {
        let mut terminal = Terminal::new(80, 30).unwrap();
        let text = "é".repeat(80 * 30);
        terminal.write(text.as_bytes());
        assert!(terminal.set_selection(Some(SelectionRange {
            start: GridPoint { x: 0, y: 0 },
            end: GridPoint { x: 79, y: 29 },
            rectangle: false,
        })));
        let selection = terminal.native_selection().unwrap();
        let formatter = Formatter::new(&terminal).unwrap();
        formatter.selection(&selection).unwrap();

        // SAFETY: The formatter writes synchronously through the live callback.
        let limited = unsafe {
            collect_bytes(0, 4096, |writer| {
                vt::ghostty_formatter_format(formatter.handle.as_ptr(), writer)
            })
        };
        assert!(limited.is_none());
        assert_eq!(formatter.bytes().as_deref(), Some(text.as_bytes()));
    }

    #[test]
    fn formatter_accepts_empty_output_and_rejects_a_foreign_selection() {
        let mut terminal = Terminal::new(10, 3).unwrap();
        assert!(terminal.set_selection(Some(SelectionRange {
            start: GridPoint { x: 0, y: 0 },
            end: GridPoint { x: 0, y: 0 },
            rectangle: false,
        })));
        let selection = terminal.native_selection().unwrap();
        let formatter = Formatter::new(&terminal).unwrap();
        formatter.selection(&selection).unwrap();
        assert_eq!(formatter.bytes(), Some(Vec::new()));

        let other = Terminal::new(10, 3).unwrap();
        let formatter = Formatter::new(&other).unwrap();
        assert!(formatter.selection(&selection).is_none());
    }
}
