use crate::{GridPoint, GridRef, GridSpace, Terminal};
use ghostty_vt_rs_sys as vt;
use std::ptr::{self, from_ref, null};

/// Inclusive coordinates on the current screen, including its history.
#[derive(Clone, Copy)]
pub struct SelectionRange {
    pub start: GridPoint,
    pub end: GridPoint,
    pub rectangle: bool,
}

/// A selection over the terminal's grid at the time it was borrowed.
pub struct SelectionSnapshot<'terminal> {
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
                unsafe { vt::ghostty_terminal_select_word(terminal.raw(), &options, &mut native) }
            }
            SelectionKind::Line => {
                let mut options = vt::sized!(vt::TerminalSelectLineOptions);
                options.ref_ = reference;
                // SAFETY: The initialized options refer to this borrowed terminal.
                unsafe { vt::ghostty_terminal_select_line(terminal.raw(), &options, &mut native) }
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

    pub fn endpoint_in_row(&self, contains: impl Fn(u32) -> bool) -> bool {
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

    fn range(&self) -> Option<SelectionRange> {
        // SAFETY: Both endpoints still borrow this screen.
        let (start, end) = unsafe {
            (
                self.terminal
                    .native_grid_position(GridSpace::Screen, &self.native.start)?,
                self.terminal
                    .native_grid_position(GridSpace::Screen, &self.native.end)?,
            )
        };
        Some(SelectionRange {
            start,
            end,
            rectangle: self.native.rectangle,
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
        (unsafe { vt::ghostty_terminal_set(terminal.raw(), vt::TerminalOption::SELECTION, value) })
            == vt::Result::SUCCESS
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Block,
    Word,
    Line,
}

impl Terminal {
    pub fn expanded_selection(
        &self,
        start: GridPoint,
        end: GridPoint,
        kind: SelectionKind,
    ) -> Option<SelectionRange> {
        let anchor = self.grid_ref(GridSpace::Screen, start.x, start.y)?;
        let target = self.grid_ref(GridSpace::Screen, end.x, end.y)?;
        let anchor_range = SelectionSnapshot::expand(self, anchor, kind)?;
        let target_range = SelectionSnapshot::expand(self, target, kind)?;
        let selection = if (start.y, start.x) <= (end.y, end.x) {
            anchor_range.span_to(target_range)?
        } else {
            target_range.span_to(anchor_range)?
        };
        selection.range()
    }

    pub fn set_selection(&mut self, range: Option<SelectionRange>) -> bool {
        let selection = range.and_then(|range| SelectionSnapshot::from_range(self, range));
        SelectionSnapshot::apply(self, selection.as_ref())
    }

    pub fn command_output_bytes(&self, col: u16, row: u32) -> Option<Vec<u8>> {
        let cell = self.grid_ref(GridSpace::Screen, col, row)?;
        // SAFETY: The reference and returned selection borrow this unchanged grid.
        let selection = unsafe {
            let reference = cell.native_for(self)?;
            let mut native = vt::Selection::default();
            if vt::ghostty_terminal_select_output(self.raw(), &reference, &mut native)
                != vt::Result::SUCCESS
            {
                return None;
            }
            SelectionSnapshot::from_native(self, native)
        };
        self.selection_bytes(&selection)
    }
}
