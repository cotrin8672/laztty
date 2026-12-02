//! Alacritty provides cell storage, scrolling, VT operations and reflow. Its
//! default printable input path assigns widths to individual Unicode scalars.
//! Store each extended grapheme in its lead cell so the grid, CPR and renderer
//! all use the same terminal column.
use super::Screen;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point};
use alacritty_terminal::term::{TermMode, cell::Flags};
use alacritty_terminal::vte::ansi::{self, cursor_icon::CursorIcon, *};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

fn preceding_cell(screen: &Screen) -> Point {
    let grid = screen.term.grid();
    let mut point = grid.cursor.point;
    if !grid.cursor.input_needs_wrap {
        point.column.0 = point.column.0.saturating_sub(1);
    }
    if grid[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
        point.column.0 = point.column.0.saturating_sub(1);
    }
    point
}

impl Screen {
    fn extend_grapheme(&mut self, ch: char) -> bool {
        let lead = preceding_cell(self);
        let cell = &self.term.grid()[lead];
        let tail = cell.zerowidth().unwrap_or_default();
        // Bound the work/memory for arbitrarily long combining-mark streams.
        if tail.len() >= 255 {
            return ch.width() == Some(0);
        }
        self.cluster.clear();
        self.cluster.push(cell.c);
        self.cluster.extend(tail);
        self.cluster.push(ch);
        if self.cluster.graphemes(true).nth(1).is_some() {
            return false;
        }

        let old_width = 1 + usize::from(cell.flags.contains(Flags::WIDE_CHAR));
        let width = self.cluster.as_str().width().clamp(1, 2);
        if old_width == width {
            self.term.grid_mut()[lead].push_zerowidth(ch);
            return true;
        }

        let clipped = width == 2
            && lead.column == self.term.last_column()
            && !self.term.mode().contains(TermMode::LINE_WRAP);
        if clipped {
            // The base was already printed in this column. Preserve its
            // presentation selector even when there is no second column.
            self.term.grid_mut()[lead].push_zerowidth(ch);
            self.term.grid_mut().cursor.input_needs_wrap = true;
            return true;
        }
        let old = cell.clone();
        let cursor = &mut self.term.grid_mut().cursor;
        cursor.point = lead;
        cursor.input_needs_wrap = false;
        if self.term.mode().contains(TermMode::INSERT) {
            self.term.delete_chars(old_width);
        }
        // Let the terminal perform pending wrap, insert-mode shifting and
        // scrolling exactly as it does for an ordinary 1- or 2-column glyph.
        self.term.input(if width == 2 { '\u{3000}' } else { ' ' });
        let destination = preceding_cell(self);
        let cell = &mut self.term.grid_mut()[destination];
        cell.c = old.c;
        cell.extra = old.extra;
        cell.push_zerowidth(ch);
        true
    }
}

// A control operation can address/overwrite cells or change attributes. Only
// consecutive printable characters can extend the preceding printed grapheme.
macro_rules! forward {
    ($( $name:ident ( $( $arg:ident : $ty:ty ),* ) );* $(;)?) => {
        $(fn $name(&mut self, $( $arg: $ty ),*) {
            self.join_previous = false;
            self.term.$name($( $arg ),*);
        })*
    };
}

impl Handler for Screen {
    fn input(&mut self, ch: char) {
        let extended = self.join_previous && !ch.is_ascii() && self.extend_grapheme(ch);
        if !extended {
            self.join_previous = ch.is_ascii()
                || !(ch.width() == Some(2)
                    && self.term.grid().cursor.point.column == self.term.last_column()
                    && !self.term.mode().contains(TermMode::LINE_WRAP));
            self.term.input(ch);
        }
        if self.term.selection.is_some() && self.join_previous {
            let point = preceding_cell(self);
            let last = if self.term.mode().contains(TermMode::INSERT) {
                self.term.last_column()
            } else {
                Column(
                    point.column.0
                        + usize::from(self.term.grid()[point].flags.contains(Flags::WIDE_CHAR)),
                )
            };
            self.invalidate_written(point, last);
        }
    }
    fn delete_chars(&mut self, n: usize) {
        self.join_previous = false;
        self.invalidate_written(self.term.grid().cursor.point, self.term.last_column());
        self.term.delete_chars(n);
    }
    fn insert_blank(&mut self, n: usize) {
        self.join_previous = false;
        self.invalidate_written(self.term.grid().cursor.point, self.term.last_column());
        self.term.insert_blank(n);
    }
    fn erase_chars(&mut self, n: usize) {
        self.join_previous = false;
        let point = self.term.grid().cursor.point;
        self.invalidate_written(
            point,
            Column(
                point
                    .column
                    .0
                    .saturating_add(n.saturating_sub(1))
                    .min(self.term.last_column().0),
            ),
        );
        self.term.erase_chars(n);
    }
    fn set_private_mode(&mut self, mode: PrivateMode) {
        self.join_previous = false;
        if mode == PrivateMode::Unknown(9001) {
            self.win32_input = true;
        }
        self.term.set_private_mode(mode);
    }
    fn unset_private_mode(&mut self, mode: PrivateMode) {
        self.join_previous = false;
        if mode == PrivateMode::Unknown(9001) {
            self.win32_input = false;
        }
        self.term.unset_private_mode(mode);
    }
    fn report_private_mode(&mut self, mode: PrivateMode) {
        self.join_previous = false;
        if mode == PrivateMode::Unknown(9001) {
            use alacritty_terminal::event::{Event, EventListener};
            let state = if self.win32_input { 1 } else { 2 };
            self.events
                .send_event(Event::PtyWrite(format!("\x1b[?9001;{state}$y")));
        } else {
            self.term.report_private_mode(mode);
        }
    }
    fn reset_state(&mut self) {
        self.join_previous = false;
        self.win32_input = false;
        self.term.reset_state();
    }
    forward! {
        set_title(title: Option<String>); set_cursor_style(style: Option<CursorStyle>);
        set_cursor_shape(shape: ansi::CursorShape); goto(line: i32, col: usize);
        goto_line(line: i32); goto_col(col: usize);
        move_up(n: usize); move_down(n: usize); identify_terminal(intermediate: Option<char>);
        device_status(n: usize); move_forward(n: usize); move_backward(n: usize);
        move_down_and_cr(n: usize); move_up_and_cr(n: usize); put_tab(n: u16);
        backspace(); carriage_return(); linefeed(); bell(); substitute(); newline();
        set_horizontal_tabstop(); scroll_up(n: usize); scroll_down(n: usize);
        insert_blank_lines(n: usize); delete_lines(n: usize);
        move_backward_tabs(n: u16); move_forward_tabs(n: u16);
        save_cursor_position(); restore_cursor_position(); clear_line(mode: LineClearMode);
        clear_screen(mode: ClearMode); clear_tabs(mode: TabulationClearMode); set_tabs(n: u16);
        reverse_index(); terminal_attribute(attr: Attr); set_mode(mode: Mode);
        unset_mode(mode: Mode); report_mode(mode: Mode);
        set_scrolling_region(top: usize, bottom: Option<usize>);
        set_keypad_application_mode(); unset_keypad_application_mode();
        set_active_charset(index: CharsetIndex); configure_charset(index: CharsetIndex, set: StandardCharset);
        set_color(index: usize, color: Rgb); dynamic_color_sequence(prefix: String, index: usize, end: &str);
        reset_color(index: usize); clipboard_store(kind: u8, data: &[u8]); clipboard_load(kind: u8, end: &str);
        decaln(); push_title(); pop_title(); text_area_size_pixels(); text_area_size_chars();
        set_hyperlink(link: Option<Hyperlink>); set_mouse_cursor_icon(icon: CursorIcon);
        report_keyboard_mode(); push_keyboard_mode(mode: KeyboardModes); pop_keyboard_modes(n: u16);
        set_keyboard_mode(mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        set_modify_other_keys(mode: ModifyOtherKeys); report_modify_other_keys();
        set_scp(path: ScpCharPath, update: ScpUpdateMode);
    }
}
