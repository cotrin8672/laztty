use super::Terminal;
use crate::KittyKeyboardFlags;
pub(super) use laztty_ghostty::{GridPoint, GridSpace};
use laztty_ghostty::{GridRef, Overscan, RenderSnapshot, Scrollbar, TextCell};

impl Terminal {
    pub(crate) fn grid_size(&self) -> (u16, u16) {
        self.native.grid_size()
    }

    pub(crate) fn history_rows(&self) -> u32 {
        self.native.history_rows()
    }

    pub(super) fn grid_ref(&self, space: GridSpace, col: u16, row: u32) -> Option<GridRef<'_>> {
        self.native.grid_ref(space, col, row)
    }

    pub(crate) fn row_wrap(&self, row: u32) -> bool {
        self.native.row_wrap(row)
    }

    pub(crate) fn text_cell(&self, col: u16, screen_row: u32, with_link: bool) -> Option<TextCell> {
        self.native.text_cell(col, screen_row, with_link)
    }

    pub(super) fn cols(&self) -> u16 {
        self.native.cols()
    }

    pub(super) fn rows(&self) -> u16 {
        self.native.rows()
    }

    pub(super) fn cursor_position(&self) -> (u16, u16) {
        self.native.cursor_position()
    }

    pub(super) fn alternate(&self) -> bool {
        self.native.alternate()
    }

    pub(crate) fn kitty_keyboard_flags(&self) -> KittyKeyboardFlags {
        self.native.kitty_keyboard_flags()
    }

    pub(crate) fn underline_color_status(&self) -> Option<String> {
        self.native.underline_color_status()
    }

    pub(super) fn scrollbar(&self) -> Scrollbar {
        self.native.scrollbar()
    }

    pub(super) fn with_render_snapshot<T>(
        &self,
        overscan: Option<Overscan>,
        read: impl FnOnce(&mut RenderSnapshot<'_>) -> Option<T>,
    ) -> Option<T> {
        self.native.with_render_snapshot(overscan, read)
    }
}
