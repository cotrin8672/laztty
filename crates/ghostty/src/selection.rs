use crate::{GridPoint, GridRef, GridSpace, Terminal};
use libghostty_vt::selection::Selection;

/// Inclusive coordinates on the current screen, including its history.
#[derive(Clone, Copy)]
pub struct SelectionRange {
    pub start: GridPoint,
    pub end: GridPoint,
    pub rectangle: bool,
}

/// A selection over the terminal's grid at the time it was borrowed.
pub struct SelectionSnapshot<'terminal> {
    pub(crate) terminal: &'terminal Terminal,
    pub(crate) inner: Selection<'terminal>,
}

impl<'terminal> SelectionSnapshot<'terminal> {
    pub(crate) fn new(terminal: &'terminal Terminal, inner: Selection<'terminal>) -> Self {
        Self { terminal, inner }
    }

    fn from_range(terminal: &'terminal Terminal, range: SelectionRange) -> Option<Self> {
        let start = terminal.grid_ref(GridSpace::Screen, range.start.x, range.start.y)?;
        let end = terminal.grid_ref(GridSpace::Screen, range.end.x, range.end.y)?;
        Some(Self::new(
            terminal,
            Selection::new(&terminal.inner, start.inner, end.inner, range.rectangle),
        ))
    }

    fn expand(
        terminal: &'terminal Terminal,
        grid: GridRef<'terminal>,
        kind: SelectionKind,
    ) -> Option<Self> {
        let inner = match kind {
            SelectionKind::Word => {
                let select = terminal.inner.select_word(grid.inner);
                match terminal.word_separators.as_deref() {
                    Some(separators) => select.with_boundary_codepoints(separators).finish(),
                    None => select.finish(),
                }
            }
            SelectionKind::Line => terminal.inner.select_line(grid.inner).finish(),
            _ => return None,
        }
        .ok()??;
        Some(Self::new(terminal, inner))
    }

    pub fn endpoint_in_row(&self, contains: impl Fn(u32) -> bool) -> bool {
        [self.inner.start(), self.inner.end()]
            .into_iter()
            .any(|endpoint| {
                self.terminal
                    .position(endpoint, GridSpace::Screen)
                    .is_some_and(|point| contains(point.y))
            })
    }
}

pub use laztty_terminal_api::SelectionKind;

impl Terminal {
    pub fn expanded_selection(
        &self,
        start: GridPoint,
        end: GridPoint,
        kind: SelectionKind,
    ) -> Option<SelectionRange> {
        let anchor = self.grid_ref(GridSpace::Screen, start.x, start.y)?;
        let target = self.grid_ref(GridSpace::Screen, end.x, end.y)?;
        let anchor = SelectionSnapshot::expand(self, anchor, kind)?;
        let target = SelectionSnapshot::expand(self, target, kind)?;
        let (first, last) = if (start.y, start.x) <= (end.y, end.x) {
            (anchor.inner.start(), target.inner.end())
        } else {
            (target.inner.start(), anchor.inner.end())
        };
        Some(SelectionRange {
            start: self.position(first, GridSpace::Screen)?,
            end: self.position(last, GridSpace::Screen)?,
            rectangle: false,
        })
    }

    pub fn set_selection(&mut self, range: Option<SelectionRange>) -> bool {
        let selection = range.and_then(|range| SelectionSnapshot::from_range(self, range));
        self.inner
            .set_selection(selection.map(|snapshot| snapshot.inner))
            .is_ok()
    }

    pub fn command_output_bytes(&self, col: u16, row: u32) -> Option<Vec<u8>> {
        let cell = self.grid_ref(GridSpace::Screen, col, row)?;
        let selection = self.inner.select_output(cell.inner).ok()??;
        self.selection_bytes(&SelectionSnapshot::new(self, selection))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_terminal_api::TerminalSettings;

    #[test]
    fn custom_word_separators_change_native_selection() {
        let mut terminal = Terminal::new(20, 4).unwrap();
        terminal.write(b"ab:cd xyz");
        let point = GridPoint { x: 4, y: 0 };
        for (separators, selected) in [(" ", "ab:cd"), (" :", "cd")] {
            terminal
                .set_terminal_settings(&TerminalSettings {
                    word_separators: Some(separators.into()),
                    ..Default::default()
                })
                .unwrap();
            let range = terminal
                .expanded_selection(point, point, SelectionKind::Word)
                .unwrap();
            assert!(terminal.set_selection(Some(range)));
            let selection = terminal.native_selection().unwrap();
            assert_eq!(
                terminal.selection_bytes(&selection).unwrap(),
                selected.as_bytes()
            );
        }
    }

    #[test]
    fn configured_history_limit_is_retained_when_clearing_history() {
        let mut roomy = Terminal::new(40, 4).unwrap();
        let mut compact = Terminal::new(40, 4).unwrap();
        compact
            .set_terminal_settings(&TerminalSettings {
                history_lines: 20,
                ..Default::default()
            })
            .unwrap();
        let text = b"line\r\n".repeat(2000);
        roomy.write(&text);
        compact.write(&text);
        assert_eq!(compact.inner.scrollback_max_lines().unwrap(), Some(20));
        assert_eq!(roomy.inner.scrollback_max_lines().unwrap(), Some(10_000));
        assert!(compact.scrollbar().total < roomy.scrollbar().total / 2);
        compact.clear_scrollback();
        assert_eq!(compact.inner.scrollback_max_lines().unwrap(), Some(20));
        compact.write(&text);
        assert!(compact.scrollbar().total < roomy.scrollbar().total / 2);
    }
}
