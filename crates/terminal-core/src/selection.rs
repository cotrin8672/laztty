#![forbid(unsafe_code)]

use super::{Screen, TerminalSession};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Block,
    Word,
    Line,
}

impl Screen {
    pub(crate) fn pointer_row(&self, row: i32) -> Option<u32> {
        if self.ghostty.hold_deadline().is_some() {
            return None;
        }
        let (_, rows) = self.ghostty.grid_size();
        let top = self
            .ghostty
            .history_rows()
            .saturating_sub(self.ghostty.scroll_offset() as u32);
        match row {
            -1 if self.scroll_fraction > 0.0 => top.checked_sub(1),
            row if (0..i32::from(rows)).contains(&row) => Some(top + row as u32),
            _ => None,
        }
    }

    fn selection_row(&self, row: i32) -> Option<u32> {
        self.pointer_row(row.min(i32::from(self.ghostty.grid_size().1) - 1))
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
        let screen = self.shared.screen.lock().unwrap();
        screen.ghostty.command_output(col, screen.pointer_row(row)?)
    }

    /// Extend from the existing mouse anchor or start an anchor at this cell.
    pub fn selection_shift_click(&self, col: u16, row: u16, right_half: bool, block: bool) {
        self.selection_shift_click_at(col, i32::from(row), right_half, block);
    }

    pub fn selection_shift_click_at(&self, col: u16, row: i32, right_half: bool, block: bool) {
        let mut screen = self.shared.screen.lock().unwrap();
        if let Some(row) = screen.selection_row(row) {
            screen
                .ghostty
                .selection_shift_click(col, row, right_half, block);
            drop(screen);
            self.shared.dirty();
        }
    }

    pub fn selection_start(&self, col: u16, row: u16, right_half: bool, kind: SelectionKind) {
        self.selection_start_at(col, i32::from(row), right_half, kind);
    }

    pub fn selection_start_at(&self, col: u16, row: i32, right_half: bool, kind: SelectionKind) {
        let changed = self
            .shared
            .screen
            .lock()
            .unwrap()
            .begin_selection(col, row, right_half, kind);
        if changed {
            self.shared.dirty();
        }
    }

    pub fn selection_extend(&self, col: u16, row: u16, right_half: bool) {
        self.selection_extend_at(col, i32::from(row), right_half);
    }

    pub fn selection_extend_at(&self, col: u16, row: i32, right_half: bool) {
        let changed = self
            .shared
            .screen
            .lock()
            .unwrap()
            .extend_selection(col, row, right_half);
        if changed {
            self.shared.dirty();
        }
    }

    pub fn clear_selection(&self) {
        let changed = self.shared.screen.lock().unwrap().ghostty.clear_selection();
        if changed {
            self.shared.dirty();
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        self.shared.screen.lock().unwrap().selected_text()
    }
}

#[cfg(test)]
mod tests;
