//! Reconstruct in wire order before the GUI can coalesce received snapshots.
use super::{AppliedCells, CELL_CACHE_BYTES, CellEpoch, MAX_FRAME_TEXT_BYTES};
use crate::session_wire::{Snapshot, fits_cell_limit};
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(crate) struct ReceivedCells {
    epoch: Option<CellEpoch>,
    panes: BTreeMap<u64, ([u16; 4], Arc<AppliedCells>)>,
}

impl ReceivedCells {
    /// Returns false for a missing base. Keep the last display and request a full
    /// view; never acknowledge partially reconstructed cells as a new base.
    pub(crate) fn apply(&mut self, snapshot: &mut Snapshot) -> Result<bool> {
        ensure!(
            fits_cell_limit(&snapshot.panes, &snapshot.dormant),
            "session frame exceeds the cell limit"
        );
        ensure!(
            snapshot
                .panes
                .iter()
                .try_fold(0usize, |total, pane| {
                    total.checked_add(pane.frame.text_byte_count())
                })
                .is_some_and(|total| total <= MAX_FRAME_TEXT_BYTES),
            "session frame exceeds the text limit"
        );
        let epoch = CellEpoch {
            revision: snapshot.revision,
            layout: snapshot.layout_revision,
            tab: snapshot.tab,
            grid: snapshot.grid,
        };
        for pane in &snapshot.panes {
            if let Some(delta) = &pane.frame.cell_delta
                && (self.epoch
                    != Some(CellEpoch {
                        revision: delta.base,
                        ..epoch
                    })
                    || self
                        .panes
                        .get(&pane.id)
                        .is_none_or(|(rect, _)| *rect != pane.rect))
            {
                *self = Self::default();
                return Ok(false);
            }
        }
        let mut panes = BTreeMap::new();
        let mut remaining = CELL_CACHE_BYTES;
        for pane in &mut snapshot.panes {
            if !pane.frame.cache_cells && pane.frame.cell_delta.is_none() {
                // A self-contained frame outside the cache budget needs no
                // baseline. Leave its decoding on the legacy path.
                continue;
            }
            let previous = self.panes.get(&pane.id).map(|(_, cells)| cells.as_ref());
            let cells = Arc::new(pane.frame.apply_cells(previous)?);
            if pane.frame.cache_cells
                && let Some(left) = remaining.checked_sub(cells.retained_bytes)
            {
                remaining = left;
                ensure!(
                    panes
                        .insert(pane.id, (pane.rect, Arc::clone(&cells)))
                        .is_none(),
                    "duplicate pane in the cell delta cache"
                );
            }
            pane.frame.applied_cells = Some(cells);
        }
        *self = Self {
            epoch: Some(epoch),
            panes,
        };
        Ok(true)
    }
}
