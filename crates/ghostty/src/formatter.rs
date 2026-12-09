use crate::{GridSpace, Terminal, selection::SelectionSnapshot};
use libghostty_vt::{
    fmt::{Extras, Format, Formatter},
    selection::Selection,
};

impl Terminal {
    pub fn selection_bytes(&self, selection: &SelectionSnapshot<'_>) -> Option<Vec<u8>> {
        if !std::ptr::eq(selection.terminal, self) {
            return None;
        }
        let mut formatter = Formatter::new(&self.inner).ok()?;
        formatter
            .set_selection(Some(selection.inner))
            .ok()?
            .set_unwrap(!selection.inner.rectangle())
            .ok()?;
        Some(formatter.format_alloc(None).ok()?.to_vec())
    }

    pub fn scrolling_region_bytes(&self) -> Option<Vec<u8>> {
        // Limit formatting to one cell and request the DEC margin state.
        let cell = self.grid_ref(GridSpace::Active, 0, 0)?.inner;
        let selection = Selection::new(&self.inner, cell, cell, false);
        let mut formatter = Formatter::new(&self.inner).ok()?;
        formatter
            .set_format(Format::Vt)
            .ok()?
            .set_extras(Extras::SCROLLING_REGION)
            .ok()?
            .set_selection(Some(selection))
            .ok()?;
        Some(formatter.format_alloc(None).ok()?.to_vec())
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
        assert_eq!(
            terminal.selection_bytes(&selection).as_deref(),
            Some(text.as_bytes())
        );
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
        assert_eq!(terminal.selection_bytes(&selection), Some(Vec::new()));
        let other = Terminal::new(8, 2).unwrap();
        assert!(other.selection_bytes(&selection).is_none());
    }
}
