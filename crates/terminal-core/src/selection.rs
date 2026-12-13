#![forbid(unsafe_code)]

use super::{Screen, TerminalSession};

pub use laztty_ghostty::SelectionKind;

impl Screen {
    pub(crate) fn pointer_row(&self, row: i32) -> Option<u32> {
        self.row_at_scroll_offset(
            row,
            self.ghostty.scroll_offset() as u32,
            self.scroll_fraction > 0.0,
        )
    }

    pub(crate) fn row_at_scroll_offset(
        &self,
        row: i32,
        offset: u32,
        preceding: bool,
    ) -> Option<u32> {
        if self.ghostty.hold_deadline().is_some() {
            return None;
        }
        let (_, rows) = self.ghostty.native().grid_size();
        let top = self.ghostty.native().history_rows().checked_sub(offset)?;
        match row {
            -1 if preceding => top.checked_sub(1),
            row if (0..i32::from(rows)).contains(&row) => top.checked_add(row as u32),
            _ => None,
        }
    }

    fn command_output_from_frame(
        &self,
        col: u16,
        row: i32,
        scroll_offset: u32,
        screen_revision: u64,
    ) -> Option<String> {
        if self.revision != screen_revision {
            return None;
        }
        let row = self.row_at_scroll_offset(row, scroll_offset, true)?;
        self.ghostty.command_output(col, row)
    }

    fn selection_row(&self, row: i32) -> Option<u32> {
        self.pointer_row(row.min(i32::from(self.ghostty.native().grid_size().1) - 1))
    }

    fn begin_selection(&mut self, col: u16, row: i32, right: bool, kind: SelectionKind) -> bool {
        let Some(row) = self.selection_row(row) else {
            return false;
        };
        self.ghostty.selection_start(col, row, right, kind);
        true
    }

    fn extend_selection(&mut self, col: u16, row: i32, right: bool) -> bool {
        let Some(row) = self.selection_row(row) else {
            return false;
        };
        self.ghostty.selection_extend(col, row, right);
        true
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.ghostty.selected_text()
    }
}

impl TerminalSession {
    pub fn command_output_at(&self, col: u16, row: i32) -> Option<String> {
        self.worker
            .query(move |screen| screen.ghostty.command_output(col, screen.pointer_row(row)?))
    }

    /// Resolve the hit in the displayed viewport even if a wheel step has moved it.
    /// The revision is required because output and reflow can change row identity.
    pub fn command_output_from_frame(
        &self,
        col: u16,
        row: i32,
        scroll_offset: u32,
        screen_revision: u64,
    ) -> Option<String> {
        self.worker.query(move |screen| {
            screen.command_output_from_frame(col, row, scroll_offset, screen_revision)
        })
    }

    /// Extend from the existing mouse anchor or start an anchor at this cell.
    pub fn selection_shift_click(&self, col: u16, row: u16, right_half: bool, block: bool) {
        self.selection_shift_click_at(col, i32::from(row), right_half, block);
    }

    pub fn selection_shift_click_at(&self, col: u16, row: i32, right_half: bool, block: bool) {
        self.worker.update(true, move |screen| {
            let Some(row) = screen.selection_row(row) else {
                return ((), false);
            };
            screen
                .ghostty
                .selection_shift_click(col, row, right_half, block);
            ((), true)
        });
    }

    pub fn selection_start(&self, col: u16, row: u16, right_half: bool, kind: SelectionKind) {
        self.selection_start_at(col, i32::from(row), right_half, kind);
    }

    pub fn selection_start_at(&self, col: u16, row: i32, right_half: bool, kind: SelectionKind) {
        self.worker.update(true, move |screen| {
            ((), screen.begin_selection(col, row, right_half, kind))
        });
    }

    pub fn selection_extend(&self, col: u16, row: u16, right_half: bool) {
        self.selection_extend_at(col, i32::from(row), right_half);
    }

    pub fn selection_extend_at(&self, col: u16, row: i32, right_half: bool) {
        self.worker.update(true, move |screen| {
            ((), screen.extend_selection(col, row, right_half))
        });
    }

    pub fn clear_selection(&self) {
        self.worker
            .update(true, |screen| ((), screen.ghostty.clear_selection()));
    }

    pub fn selection_text(&self) -> Option<String> {
        self.worker.query(|screen| screen.selected_text())
    }
}

#[cfg(test)]
mod tests;
