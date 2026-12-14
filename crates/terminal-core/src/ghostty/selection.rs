use super::{GridPoint, GridSpace, Pin, Terminal};
use crate::SelectionKind;
use laztty_ghostty::SelectionRange;

pub(super) struct MouseSelection {
    anchor: Pin,
    alternate: bool,
    right: bool,
    kind: SelectionKind,
}

impl Terminal {
    /// The row is in screen coordinates, including retained history.
    pub(crate) fn selection_start(&mut self, col: u16, row: u32, right: bool, kind: SelectionKind) {
        let cols = self.native.cols();
        self.mouse_selection = self
            .pin_at(GridSpace::Screen, col.min(cols - 1), row)
            .ok()
            .map(|anchor| MouseSelection {
                anchor,
                alternate: self.native.alternate(),
                right,
                kind,
            });
        self.selection_extend(col, row, right);
    }

    pub(crate) fn selection_shift_click(&mut self, col: u16, row: u32, right: bool, block: bool) {
        let kind = if block {
            SelectionKind::Block
        } else {
            SelectionKind::Simple
        };
        let alternate = self.native.alternate();
        if let Some(mouse) = &mut self.mouse_selection
            && mouse.alternate == alternate
            && mouse.anchor.has_value()
        {
            mouse.kind = kind;
            self.selection_extend(col, row, right);
        } else {
            self.selection_start(col, row, right, kind);
        }
    }

    pub(crate) fn selection_extend(&mut self, col: u16, row: u32, right: bool) {
        let selection = self.pointer_selection(col, row, right);
        self.install_selection(selection);
    }

    fn pointer_selection(&self, col: u16, row: u32, right: bool) -> Option<SelectionRange> {
        let mouse = self
            .mouse_selection
            .as_ref()
            .filter(|mouse| mouse.alternate == self.native.alternate())?;
        let cols = self.native.cols();
        let target = self
            .native
            .grid_ref(GridSpace::Screen, col.min(cols - 1), row)?;
        let start = mouse.anchor.point(GridSpace::Screen)?;
        let end = target.position(GridSpace::Screen)?;
        let (start, end) = match mouse.kind {
            SelectionKind::Word | SelectionKind::Line => {
                return self.native.expanded_selection(start, end, mouse.kind);
            }
            SelectionKind::Block => {
                let a = start.x + u16::from(mouse.right);
                let b = end.x + u16::from(right);
                if a == b {
                    return None;
                }
                (
                    GridPoint {
                        x: a.min(b),
                        y: start.y.min(end.y),
                    },
                    GridPoint {
                        x: a.max(b) - 1,
                        y: start.y.max(end.y),
                    },
                )
            }
            SelectionKind::Simple => {
                let width = u64::from(cols);
                let a = u64::from(start.y) * width + u64::from(start.x) + u64::from(mouse.right);
                let b = u64::from(end.y) * width + u64::from(end.x) + u64::from(right);
                if a == b {
                    return None;
                }
                let point = |index: u64| GridPoint {
                    x: (index % width) as u16,
                    y: (index / width) as u32,
                };
                (point(a.min(b)), point(a.max(b) - 1))
            }
        };
        Some(SelectionRange {
            start,
            end,
            rectangle: mouse.kind == SelectionKind::Block,
        })
    }

    pub(super) fn install_selection(&mut self, range: Option<SelectionRange>) {
        self.track_selection(range);
        self.selection_contents = self.apply_selection(range);
    }

    fn apply_selection(&mut self, range: Option<SelectionRange>) -> Option<Vec<u8>> {
        if !self.native.set_selection(range) {
            self.native.set_selection(None);
            return None;
        }
        range?;
        self.native
            .selection_bytes(&self.native.native_selection()?)
    }

    pub(crate) fn clear_selection(&mut self) -> bool {
        let changed = self.native.native_selection().is_some();
        self.mouse_selection = None;
        if let Some(copy) = &mut self.copy {
            copy.clear_selection();
        }
        self.install_selection(None);
        changed
    }

    pub(super) fn selection_intersects_active(&self) -> bool {
        // A write cannot replace rows fully above the active screen. Native
        // tracked selection endpoints already handle history eviction.
        self.selection_contents.is_some()
            && self.native.native_selection().is_some_and(|selection| {
                let history = self.native.history_rows();
                selection.endpoint_in_row(|row| row >= history)
            })
    }

    pub(super) fn selected_history(&self) -> Option<u32> {
        let history = self.native.history_rows();
        (history != 0
            && self
                .native
                .native_selection()
                .is_some_and(|selection| selection.endpoint_in_row(|row| row < history)))
        .then_some(history)
    }

    pub(super) fn invalidate_purged_selection(&mut self, prior_history: Option<u32>) {
        // A deleted tracked endpoint can clamp to a surviving native row.
        // The old selection cannot cover the new cells at that coordinate.
        if prior_history.is_some_and(|rows| self.native.history_rows() < rows) {
            self.clear_selection();
        }
    }

    pub(super) fn invalidate_changed_selection(&mut self, might_write_selection: bool) {
        let Some(original) = self.selection_contents.as_ref() else {
            return;
        };
        let selection = self.native.native_selection();
        if selection.is_none_or(|selection| {
            might_write_selection
                && self.native.selection_bytes(&selection).as_ref() != Some(original)
        }) {
            self.clear_selection();
        }
    }

    pub(super) fn refresh_selection_contents(&mut self) {
        if self.selection_contents.is_some() {
            self.selection_contents = self
                .native
                .native_selection()
                .and_then(|selection| self.native.selection_bytes(&selection));
        }
    }

    pub(crate) fn command_output(&self, col: u16, row: u32) -> Option<String> {
        let text = String::from_utf8(self.native.command_output_bytes(col, row)?).ok()?;
        (!text.is_empty()).then(|| text.replace('\n', "\r\n"))
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        let mut text = String::from_utf8(self.selection_contents.clone()?).ok()?;
        if self
            .mouse_selection
            .as_ref()
            .is_some_and(|mouse| mouse.kind == SelectionKind::Line)
            || self.copy_line_selection()
        {
            text.push('\n');
        }
        (!text.is_empty()).then(|| text.replace('\n', "\r\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    #[test]
    fn selection_resolves_both_endpoints_before_using_the_native_range() {
        let mut terminal = Terminal::new(Size::new(10, 3).unwrap()).unwrap();
        terminal.write(b"Hello");
        terminal.install_selection(Some(SelectionRange {
            start: GridPoint { x: 0, y: 0 },
            end: GridPoint { x: 4, y: 0 },
            rectangle: false,
        }));
        assert_eq!(terminal.selected_text().as_deref(), Some("Hello"));

        terminal.install_selection(Some(SelectionRange {
            start: GridPoint { x: 0, y: 0 },
            end: GridPoint { x: 0, y: u32::MAX },
            rectangle: false,
        }));
        assert!(terminal.native.native_selection().is_none());
        assert!(terminal.selected_text().is_none());
    }

    #[test]
    fn osc133_navigates_and_copies_command_output_in_history() {
        let mut terminal = Terminal::new(Size::new(20, 3).unwrap()).unwrap();
        for _ in 0..4 {
            terminal.write(b"\x1b]133;A\x07> \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\ntwo\r\n\x1b]133;D;0\x07");
        }
        terminal.write(b"\x1b]133;A\x07> ");
        assert_eq!(terminal.command_output(1, 1).as_deref(), Some("one\r\ntwo"));
        assert_eq!(terminal.command_output(0, 0), None);
        terminal.scroll(crate::Scroll::Prompts(-1));
        let offset = terminal.scroll_offset();
        assert!(offset > 0);
        terminal.scroll(crate::Scroll::Prompts(-1));
        assert!(terminal.scroll_offset() > offset);
        terminal.scroll(crate::Scroll::Prompts(1));
        assert_eq!(terminal.scroll_offset(), offset);
    }

    #[test]
    fn word_and_line_selection_use_the_native_expansion() {
        let mut terminal = Terminal::new(Size::new(20, 3).unwrap()).unwrap();
        terminal.write(b"first second\r\nthird line");

        terminal.selection_start(1, 0, false, SelectionKind::Word);
        assert_eq!(terminal.selected_text().as_deref(), Some("first"));
        terminal.selection_extend(8, 0, true);
        assert_eq!(terminal.selected_text().as_deref(), Some("first second"));

        terminal.selection_start(1, 1, false, SelectionKind::Line);
        assert_eq!(terminal.selected_text().as_deref(), Some("third line\r\n"));
    }
}
