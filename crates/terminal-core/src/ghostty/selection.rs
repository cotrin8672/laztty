use super::{
    Pin, Terminal,
    grid::{GridPoint, GridRef, GridSpace},
};
use crate::SelectionKind;
use ghostty_vt_rs_sys as vt;
use std::ptr::{self, from_ref, null};

/// Inclusive coordinates on the current screen, including its history.
pub(super) struct SelectionRange {
    pub(super) start: GridPoint,
    pub(super) end: GridPoint,
    pub(super) rectangle: bool,
}

/// A selection over the terminal's grid at the time it was borrowed.
pub(super) struct SelectionSnapshot<'terminal> {
    terminal: &'terminal Terminal,
    native: vt::Selection,
}

impl<'terminal> SelectionSnapshot<'terminal> {
    /// Both native endpoints must be valid snapshots of this terminal's
    /// active screen. Use only for successful native selection queries.
    pub(super) unsafe fn from_native(terminal: &'terminal Terminal, native: vt::Selection) -> Self {
        Self { terminal, native }
    }

    /// The returned ABI value may only be used with this terminal while the
    /// borrow is live. The caller must not retain the untracked grid refs.
    pub(super) unsafe fn native_for(&self, terminal: &Terminal) -> Option<&vt::Selection> {
        ptr::eq(self.terminal, terminal).then_some(&self.native)
    }

    fn from_range(terminal: &'terminal Terminal, range: SelectionRange) -> Option<Self> {
        let start = terminal.grid_ref(GridSpace::Screen, range.start.x, range.start.y)?;
        let end = terminal.grid_ref(GridSpace::Screen, range.end.x, range.end.y)?;
        // SAFETY: Both endpoints have just been resolved from the same grid.
        let (start, end) = unsafe { (start.native_for(terminal)?, end.native_for(terminal)?) };
        Some(Self {
            terminal,
            native: vt::Selection {
                start,
                end,
                rectangle: range.rectangle,
            },
        })
    }

    fn expand(
        terminal: &'terminal Terminal,
        reference: GridRef<'terminal>,
        kind: SelectionKind,
    ) -> Option<Self> {
        // SAFETY: Use this grid ref only for the duration of the select call.
        let reference = unsafe { reference.native_for(terminal) }?;
        let mut native = vt::Selection::default();
        let result = match kind {
            SelectionKind::Word => {
                let mut options = vt::sized!(vt::TerminalSelectWordOptions);
                options.ref_ = reference;
                // SAFETY: The initialized options refer to this borrowed terminal.
                unsafe {
                    vt::ghostty_terminal_select_word(terminal.handle(), &options, &mut native)
                }
            }
            SelectionKind::Line => {
                let mut options = vt::sized!(vt::TerminalSelectLineOptions);
                options.ref_ = reference;
                // SAFETY: The initialized options refer to this borrowed terminal.
                unsafe {
                    vt::ghostty_terminal_select_line(terminal.handle(), &options, &mut native)
                }
            }
            _ => return None,
        };
        (result == vt::Result::SUCCESS).then_some(Self { terminal, native })
    }

    fn span_to(self, end: Self) -> Option<Self> {
        ptr::eq(self.terminal, end.terminal).then_some(Self {
            terminal: self.terminal,
            native: vt::Selection {
                start: self.native.start,
                end: end.native.end,
                rectangle: false,
            },
        })
    }

    fn endpoint_in_row(&self, contains: impl Fn(u32) -> bool) -> bool {
        [&self.native.start, &self.native.end]
            .into_iter()
            .any(|endpoint| {
                // SAFETY: The endpoints are snapshots of this borrowed terminal.
                unsafe {
                    self.terminal
                        .native_grid_position(GridSpace::Screen, endpoint)
                }
                .is_some_and(|point| contains(point.y))
            })
    }

    fn apply(terminal: &Terminal, selection: Option<&Self>) -> bool {
        let value = if let Some(selection) = selection {
            // SAFETY: The FFI copies the endpoints into a tracked selection.
            let Some(value) = (unsafe { selection.native_for(terminal) }) else {
                return false;
            };
            from_ref(value).cast()
        } else {
            null()
        };
        // SAFETY: SELECTION accepts a GhosttySelection or NULL. Changing the
        // tracked selection leaves the screen's cells and pages intact.
        (unsafe {
            vt::ghostty_terminal_set(terminal.handle(), vt::TerminalOption::SELECTION, value)
        }) == vt::Result::SUCCESS
    }
}

pub(super) struct MouseSelection {
    anchor: Pin,
    alternate: bool,
    right: bool,
    kind: SelectionKind,
}

impl Terminal {
    /// The row is in screen coordinates, including retained history.
    pub(crate) fn selection_start(&mut self, col: u16, row: u32, right: bool, kind: SelectionKind) {
        let cols = self.cols();
        self.mouse_selection = self
            .pin_at(GridSpace::Screen, col.min(cols - 1), row)
            .ok()
            .map(|anchor| MouseSelection {
                anchor,
                alternate: self.alternate(),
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
        let alternate = self.alternate();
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
        self.selection_contents = self.apply_selection(selection.as_ref());
    }

    fn pointer_selection(&self, col: u16, row: u32, right: bool) -> Option<SelectionSnapshot<'_>> {
        let mouse = self
            .mouse_selection
            .as_ref()
            .filter(|mouse| mouse.alternate == self.alternate())?;
        let cols = self.cols();
        let target = self.grid_ref(GridSpace::Screen, col.min(cols - 1), row)?;
        let start = mouse.anchor.point(GridSpace::Screen)?;
        let end = target.position(GridSpace::Screen)?;
        let (start, end) = match mouse.kind {
            SelectionKind::Word | SelectionKind::Line => {
                let anchor = self.grid_ref(GridSpace::Screen, start.x, start.y)?;
                let anchor_range = SelectionSnapshot::expand(self, anchor, mouse.kind)?;
                let target_range = SelectionSnapshot::expand(self, target, mouse.kind)?;
                return if (start.y, start.x) <= (end.y, end.x) {
                    anchor_range.span_to(target_range)
                } else {
                    target_range.span_to(anchor_range)
                };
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
        SelectionSnapshot::from_range(
            self,
            SelectionRange {
                start,
                end,
                rectangle: mouse.kind == SelectionKind::Block,
            },
        )
    }

    pub(super) fn install_selection(&mut self, range: Option<SelectionRange>) {
        let selection = range.and_then(|range| SelectionSnapshot::from_range(self, range));
        self.selection_contents = self.apply_selection(selection.as_ref());
    }

    fn apply_selection(&self, selection: Option<&SelectionSnapshot<'_>>) -> Option<Vec<u8>> {
        if !SelectionSnapshot::apply(self, selection) {
            SelectionSnapshot::apply(self, None);
            return None;
        }
        selection?;
        self.selection_bytes(&self.native_selection()?)
    }

    pub(crate) fn clear_selection(&mut self) -> bool {
        let changed = self.native_selection().is_some();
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
            && self.native_selection().is_some_and(|selection| {
                let history = self.history_rows();
                selection.endpoint_in_row(|row| row >= history)
            })
    }

    pub(super) fn selected_history(&self) -> Option<u32> {
        let history = self.history_rows();
        (history != 0
            && self
                .native_selection()
                .is_some_and(|selection| selection.endpoint_in_row(|row| row < history)))
        .then_some(history)
    }

    pub(super) fn invalidate_purged_selection(&mut self, prior_history: Option<u32>) {
        // A deleted tracked endpoint can clamp to a surviving native row.
        // The old selection cannot cover the new cells at that coordinate.
        if prior_history.is_some_and(|rows| self.history_rows() < rows) {
            self.clear_selection();
        }
    }

    pub(super) fn invalidate_changed_selection(&mut self, might_write_selection: bool) {
        let Some(original) = self.selection_contents.as_ref() else {
            return;
        };
        let selection = self.native_selection();
        if selection.is_none_or(|selection| {
            might_write_selection && self.selection_bytes(&selection).as_ref() != Some(original)
        }) {
            self.clear_selection();
        }
    }

    pub(super) fn refresh_selection_contents(&mut self) {
        if self.selection_contents.is_some() {
            self.selection_contents = self
                .native_selection()
                .and_then(|selection| self.selection_bytes(&selection));
        }
    }

    pub(crate) fn command_output(&self, col: u16, row: u32) -> Option<String> {
        let cell = self.grid_ref(GridSpace::Screen, col, row)?;
        // SAFETY: The reference and returned selection borrow this unchanged grid.
        let selection = unsafe {
            let reference = cell.native_for(self)?;
            let mut native = vt::Selection::default();
            if vt::ghostty_terminal_select_output(self.handle(), &reference, &mut native)
                != vt::Result::SUCCESS
            {
                return None;
            }
            SelectionSnapshot::from_native(self, native)
        };
        let text = String::from_utf8(self.selection_bytes(&selection)?).ok()?;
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
        assert!(terminal.native_selection().is_none());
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
