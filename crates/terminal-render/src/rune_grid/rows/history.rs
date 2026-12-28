//! Carry both shape keys across an exact viewport identity or a validated patch.
//! A missing base (including a skipped GUI frame) always takes the full path.
use super::{Cell, GridCursors};
use laztty_display::RowDelta;
use std::sync::{Arc, Weak};

type Keys = (u64, u64);

struct Base {
    cells: Weak<Vec<Cell>>,
    grid: (u16, u16),
    caret: Option<(u16, u16)>,
}

#[derive(Default)]
pub(super) struct History {
    base: Option<Base>,
    keys: Vec<Keys>,
    old: Vec<Keys>,
}

pub(super) struct Reuse<'a> {
    delta: Option<&'a RowDelta>,
    old_caret: Option<(u16, u16)>,
    caret: Option<(u16, u16)>,
}

impl History {
    pub(super) fn begin<'a>(
        &mut self,
        cells: &[Cell],
        grid: (u16, u16),
        c: GridCursors<'a>,
    ) -> Option<Reuse<'a>> {
        let previous = self.base.take();
        std::mem::swap(&mut self.keys, &mut self.old);
        self.keys.clear();
        let frame = c.frame?;
        if !c.selection.is_empty()
            || !c.extra.is_empty()
            || !c.inactive.is_empty()
            || (frame.cols, frame.rows) != grid
            || !std::ptr::eq(cells, frame.cells.as_slice())
        {
            return None;
        }
        let current = Arc::downgrade(&frame.cells);
        self.base = Some(Base {
            cells: current.clone(),
            grid,
            caret: c.caret,
        });
        let previous = previous.filter(|old| old.grid == grid)?;
        let delta = if current.ptr_eq(&previous.cells) {
            None
        } else {
            Some(
                frame
                    .row_delta
                    .as_deref()
                    .filter(|d| d.connects(&previous.cells, &current, grid))?,
            )
        };
        Some(Reuse {
            delta,
            old_caret: previous.caret,
            caret: c.caret,
        })
    }

    pub(super) fn lookup(&self, reuse: Option<&Reuse<'_>>, row: u16) -> Option<Keys> {
        let reuse = reuse?;
        let old = match reuse.delta {
            Some(d) => d.source(row)?,
            None => row,
        };
        // Ligature cuts are relative to the row, including when it moves.
        let column =
            |caret: Option<(u16, u16)>, index| caret.filter(|&(_, y)| y == index).map(|(x, _)| x);
        if column(reuse.old_caret, old) != column(reuse.caret, row) {
            return None;
        }
        self.old.get(usize::from(old)).copied()
    }

    pub(super) fn record(&mut self, keys: Keys) {
        if self.base.is_some() {
            self.keys.push(keys);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::blank_frame;
    use laztty_display::Frame;

    fn begin<'a>(history: &mut History, frame: &'a Frame) -> Option<Reuse<'a>> {
        history.begin(
            &frame.cells,
            (frame.cols, frame.rows),
            GridCursors::from_frame(frame, true),
        )
    }

    fn record(history: &mut History) {
        for n in 0..4 {
            history.record((n, n + 10));
        }
    }

    #[test]
    fn only_reuse_matching_rows_and_ligature_boundaries() {
        let mut history = History::default();
        let mut frame = blank_frame(6, 4);
        frame.input_position = Some((1, 0));
        assert!(begin(&mut history, &frame).is_none());
        record(&mut history);
        frame.input_position = Some((1, 1));
        let same = begin(&mut history, &frame);
        assert_eq!(history.lookup(same.as_ref(), 0), None);
        assert_eq!(history.lookup(same.as_ref(), 1), None);
        assert_eq!(history.lookup(same.as_ref(), 2), Some((2, 12)));
        record(&mut history);
        let previous = Arc::clone(&frame.cells);
        frame.cells_mut().rotate_left(6);
        frame.cells_mut()[18].text = "new".into();
        frame.input_position = Some((1, 0));
        frame.row_delta = Some(Arc::new(RowDelta::from_patch(
            &previous,
            &frame.cells,
            (6, 4),
            1,
            &[3],
        )));
        let shifted = begin(&mut history, &frame);
        assert_eq!(history.lookup(shifted.as_ref(), 0), Some((1, 11)));
        assert_eq!(history.lookup(shifted.as_ref(), 2), Some((3, 13)));
        assert_eq!(history.lookup(shifted.as_ref(), 3), None);
    }

    #[test]
    fn unpainted_base_and_local_edits_force_full_comparison() {
        let mut frame = blank_frame(6, 4);
        let mut history = History::default();
        begin(&mut history, &frame);
        record(&mut history);
        let skipped = Arc::new(frame.cells.as_ref().clone());
        frame.cells_mut()[7].text = "X".into();
        frame.row_delta = Some(Arc::new(RowDelta::from_patch(
            &skipped,
            &frame.cells,
            (6, 4),
            0,
            &[1],
        )));
        assert!(begin(&mut history, &frame).is_none());
        record(&mut history);
        let prior = Arc::clone(&frame.cells);
        frame.cells_mut()[2].text = "Y".into();
        frame.row_delta = Some(Arc::new(RowDelta::from_patch(
            &prior,
            &frame.cells,
            (6, 4),
            0,
            &[0],
        )));
        frame.cells_mut()[20].bold = true;
        assert!(begin(&mut history, &frame).is_none());
        frame.selection.push(3..=7);
        assert!(begin(&mut history, &frame).is_none());
        frame.selection.clear();
        assert!(begin(&mut history, &frame).is_none());
    }
}
