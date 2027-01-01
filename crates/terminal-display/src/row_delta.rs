//! Row provenance for a validated, in-process viewport patch. No wire fields.
//! Weak identities do not retain the cell buffers. Copy-on-write edits detach
//! the allocation, so selection colors and host overlays invalidate the hint.
use crate::Cell;
use std::sync::{Arc, Weak};

#[derive(Debug)]
pub struct RowDelta {
    base: Weak<Vec<Cell>>,
    result: Weak<Vec<Cell>>,
    grid: (u16, u16),
    shift: i8,
    replaced: Box<[u16]>,
}

impl RowDelta {
    /// Called by the decoder after it has copied all other rows from base.
    /// New row i comes from old row i + shift. Rows are sorted and unique.
    pub fn from_patch(
        base: &Arc<Vec<Cell>>,
        result: &Arc<Vec<Cell>>,
        grid: (u16, u16),
        shift: i8,
        replaced: &[u16],
    ) -> Self {
        Self {
            base: Arc::downgrade(base),
            result: Arc::downgrade(result),
            grid,
            shift,
            replaced: replaced.into(),
        }
    }

    pub fn connects(
        &self,
        base: &Weak<Vec<Cell>>,
        result: &Weak<Vec<Cell>>,
        grid: (u16, u16),
    ) -> bool {
        self.grid == grid && self.base.ptr_eq(base) && self.result.ptr_eq(result)
    }

    pub fn source(&self, row: u16) -> Option<u16> {
        if self.replaced.binary_search(&row).is_ok() {
            return None;
        }
        row.checked_add_signed(i16::from(self.shift))
            .filter(|&i| i < self.grid.1)
    }
}
