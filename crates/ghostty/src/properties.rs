use crate::{KittyKeyboardFlags, Scrollbar, Terminal, selection::SelectionSnapshot};
use libghostty_vt::{screen::Screen, style::StyleColor};

impl Terminal {
    pub fn underline_color_status(&self) -> Option<String> {
        match self.inner.cursor_style().ok()?.underline_color {
            StyleColor::Palette(index) => Some(format!(";58:5:{}", index.0)),
            StyleColor::Rgb(color) => Some(format!(";58:2::{}:{}:{}", color.r, color.g, color.b)),
            StyleColor::None => None,
        }
    }

    pub fn cols(&self) -> u16 {
        self.inner.cols().expect("terminal columns")
    }

    pub fn rows(&self) -> u16 {
        self.inner.rows().expect("terminal rows")
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        (
            self.inner.cursor_x().unwrap_or_default(),
            self.inner.cursor_y().unwrap_or_default(),
        )
    }

    pub fn alternate(&self) -> bool {
        matches!(self.inner.active_screen(), Ok(Screen::Alternate))
    }

    pub fn kitty_keyboard_flags(&self) -> KittyKeyboardFlags {
        self.inner
            .kitty_keyboard_flags()
            .map(KittyKeyboardFlags)
            .unwrap_or_default()
    }

    pub fn scrollbar(&self) -> Scrollbar {
        let scroll = self.inner.scrollbar().expect("terminal scrollbar");
        Scrollbar {
            total: scroll.total,
            offset: scroll.offset,
            len: scroll.len,
        }
    }

    pub fn native_selection(&self) -> Option<SelectionSnapshot<'_>> {
        let selection = self.inner.selection().ok()??;
        Some(SelectionSnapshot::new(self, selection))
    }
}
