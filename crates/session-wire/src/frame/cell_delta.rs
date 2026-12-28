//! Cell differences relative to one acknowledged, same-layout snapshot.
use super::{AppliedCells, EncodedCells, bounds::BoundedVec, cell_storage, cells::CellTable};
use anyhow::{Result, ensure};
use laztty_display::{Cell, Frame};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const MAX_PATCH_ROWS: usize = 64;

#[derive(Serialize, Deserialize)]
pub(super) struct CellDelta {
    pub(super) base: u64,
    // New row i reads from old row i+shift; the exposed edge must be replaced.
    shift: i8,
    // Sorted, unique rows. The row after the viewport is the preceding row.
    rows: BoundedVec<u16, MAX_PATCH_ROWS>,
    pub(super) text_bytes: u32,
}

impl CellDelta {
    pub(super) fn unchanged(&self) -> bool {
        self.shift == 0 && self.rows.0.is_empty()
    }

    pub(super) fn encode(
        frame: &Frame,
        previous: &EncodedCells,
        base: u64,
    ) -> Result<Option<(Self, CellTable)>> {
        let cols = usize::from(frame.cols);
        let depth = usize::from(frame.rows);
        let preceding = frame.preceding.as_ref().map(|row| row.cells.as_slice());
        let old_preceding = previous.preceding.as_deref();
        if (frame.cols, frame.rows) != (previous.cols, previous.rows)
            || preceding.is_some() != old_preceding.is_some()
        {
            return Ok(None);
        }

        // Use the full format for busy screens. A one-row shift is considered
        // only if the adjacent edge actually matches; all reused rows are then
        // compared, never inferred from scroll metadata or a hash.
        let limit = (depth / 4).clamp(1, MAX_PATCH_ROWS);
        let old = &previous.viewport;
        let new = &frame.cells;
        let mut rows = Vec::new();
        for shift in [0i8, 1, -1] {
            if !has_shift_anchor(old, new, (cols, depth), shift) {
                continue;
            }
            collect_viewport_changes(&mut rows, old, new, (cols, depth), shift, limit);
            if preceding != old_preceding {
                rows.push(frame.rows);
            }
            if rows.len() > limit || rows.len() == depth + usize::from(preceding.is_some()) {
                continue;
            }

            let table = CellTable::encode(
                rows.iter().flat_map(|&i| {
                    if i == frame.rows {
                        preceding.expect("changed preceding row")
                    } else {
                        row_at(new, cols, usize::from(i))
                    }
                }),
                rows.len() * cols,
            )?;
            let text_bytes = previous.text_bytes
                - removed_text_bytes(old, old_preceding, cols, depth, shift, &rows)
                + table.text_byte_count();
            return Ok(Some((
                Self {
                    base,
                    shift,
                    rows: BoundedVec(rows),
                    text_bytes: text_bytes.try_into()?,
                },
                table,
            )));
        }
        Ok(None)
    }

    pub(super) fn apply(
        &self,
        table: &CellTable,
        previous: &AppliedCells,
        cols: u16,
        rows: u16,
        preceding: bool,
    ) -> Result<AppliedCells> {
        ensure!(
            (cols, rows) == previous.grid && preceding == previous.preceding.is_some(),
            "terminal cell delta dimensions changed"
        );
        ensure!(
            (-1..=1).contains(&self.shift)
                && (self.shift == 0 || (rows > 1 && self.exposed_row_is_replaced(rows))),
            "invalid terminal cell delta shift"
        );
        ensure!(
            self.rows.0.windows(2).all(|pair| pair[0] < pair[1])
                && self
                    .rows
                    .0
                    .last()
                    .is_none_or(|&row| row < rows || (preceding && row == rows)),
            "invalid terminal cell delta rows"
        );
        let width = usize::from(cols);
        let depth = usize::from(rows);
        let count = previous.text_bytes
            - removed_text_bytes(
                &previous.viewport,
                previous.preceding.as_deref(),
                width,
                depth,
                self.shift,
                &self.rows.0,
            )
            + table.text_byte_count();
        ensure!(
            count == self.text_bytes as usize,
            "invalid terminal cell delta text size"
        );
        let changed = table.decode(self.rows.0.len() * width)?;
        let (viewport_rows, preceding) = if self.rows.0.last() == Some(&rows) {
            let preceding = changed[changed.len() - width..].to_vec();
            (&self.rows.0[..self.rows.0.len() - 1], Some(preceding))
        } else {
            (&self.rows.0[..], previous.preceding.clone())
        };
        let viewport = if viewport_rows.is_empty() {
            Arc::clone(&previous.viewport)
        } else {
            let mut viewport = Vec::with_capacity(previous.viewport.len());
            let mut patches = viewport_rows
                .iter()
                .copied()
                .zip(changed.chunks_exact(width))
                .peekable();
            for row in 0..rows {
                if patches.peek().is_some_and(|&(index, _)| index == row) {
                    viewport.extend_from_slice(patches.next().expect("peeked patch").1);
                } else {
                    let from = source_row(usize::from(row), depth, self.shift)
                        .expect("every exposed row has a patch");
                    viewport.extend_from_slice(row_at(&previous.viewport, width, from));
                }
            }
            Arc::new(viewport)
        };
        let retained_bytes = if self.unchanged() {
            previous.retained_bytes
        } else {
            cell_storage(viewport.capacity(), preceding.as_ref(), count)
        };
        let row_delta = (!viewport_rows.is_empty()).then(|| {
            Arc::new(laztty_display::RowDelta::from_patch(
                &previous.viewport,
                &viewport,
                (cols, rows),
                self.shift,
                viewport_rows,
            ))
        });
        Ok(AppliedCells {
            row_delta,
            grid: (cols, rows),
            viewport,
            preceding,
            text_bytes: count,
            retained_bytes,
        })
    }

    fn exposed_row_is_replaced(&self, rows: u16) -> bool {
        let exposed = if self.shift == 1 { rows - 1 } else { 0 };
        self.rows.0.binary_search(&exposed).is_ok()
    }
}

fn has_shift_anchor(old: &[Cell], new: &[Cell], (cols, depth): (usize, usize), shift: i8) -> bool {
    match shift {
        0 => true,
        1 if depth >= 2 => row_at(new, cols, 0) == row_at(old, cols, 1),
        -1 if depth >= 2 => row_at(new, cols, 1) == row_at(old, cols, 0),
        _ => false,
    }
}

fn collect_viewport_changes(
    rows: &mut Vec<u16>,
    old: &[Cell],
    new: &[Cell],
    (cols, depth): (usize, usize),
    shift: i8,
    limit: usize,
) {
    rows.clear();
    if shift == 0 && std::ptr::eq(old, new) {
        return;
    }
    for (i, row) in new.chunks_exact(cols).enumerate() {
        if source_row(i, depth, shift).is_some_and(|from| row == row_at(old, cols, from)) {
            continue;
        }
        rows.push(i as u16);
        if rows.len() > limit {
            break;
        }
    }
}

fn source_row(index: usize, rows: usize, shift: i8) -> Option<usize> {
    index
        .checked_add_signed(isize::from(shift))
        .filter(|&row| row < rows)
}

fn row_at(cells: &[Cell], width: usize, row: usize) -> &[Cell] {
    &cells[row * width..][..width]
}

fn text_bytes(cells: &[Cell]) -> usize {
    cells.iter().map(|cell| cell.text.len()).sum()
}

fn removed_text_bytes(
    old: &[Cell],
    preceding: Option<&[Cell]>,
    cols: usize,
    depth: usize,
    shift: i8,
    rows: &[u16],
) -> usize {
    let discarded = match shift {
        1 => text_bytes(row_at(old, cols, 0)),
        -1 => text_bytes(row_at(old, cols, depth - 1)),
        _ => 0,
    };
    discarded
        + rows
            .iter()
            .map(|&i| {
                if usize::from(i) == depth {
                    text_bytes(preceding.expect("validated preceding row"))
                } else {
                    source_row(usize::from(i), depth, shift)
                        .map_or(0, |from| text_bytes(row_at(old, cols, from)))
                }
            })
            .sum::<usize>()
}
