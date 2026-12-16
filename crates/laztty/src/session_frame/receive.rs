//! Reconstruct in wire order before the GUI can coalesce received snapshots.
use super::{AppliedCells, CELL_CACHE_BYTES, CellEpoch, MAX_FRAME_TEXT_BYTES};
use crate::session_wire::{Snapshot, fits_cell_limit};
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(crate) struct ReceivedCells {
    epoch: Option<CellEpoch>,
    awaiting_full: bool,
    panes: BTreeMap<u64, ([u16; 4], Arc<AppliedCells>)>,
}

impl ReceivedCells {
    /// Returns false if the patch cannot be applied. Keep the last display and
    /// request a full view; never acknowledge partially reconstructed cells.
    pub(crate) fn apply(&mut self, snapshot: &mut Snapshot) -> Result<bool> {
        ensure!(
            fits_cell_limit(&snapshot.panes, &snapshot.dormant),
            "session frame exceeds the cell limit"
        );
        let text_fits = snapshot
            .panes
            .iter()
            .try_fold(0usize, |total, pane| {
                total.checked_add(pane.frame.text_byte_count())
            })
            .is_some_and(|total| total <= MAX_FRAME_TEXT_BYTES);
        if !text_fits {
            ensure!(
                snapshot
                    .panes
                    .iter()
                    .any(|pane| pane.frame.cell_delta.is_some()),
                "session frame exceeds the text limit"
            );
            return self.request_full();
        }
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
                return self.request_full();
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
            let cells = match pane.frame.apply_cells(previous) {
                Err(_) if pane.frame.cell_delta.is_some() => return self.request_full(),
                result => Arc::new(result?),
            };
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
            awaiting_full: false,
            panes,
        };
        Ok(true)
    }

    fn request_full(&mut self) -> Result<bool> {
        ensure!(
            !self.awaiting_full,
            "expected full cells after session resync"
        );
        *self = Self {
            awaiting_full: true,
            ..Self::default()
        };
        Ok(false)
    }

    pub(crate) fn awaiting_full(&self) -> bool {
        self.awaiting_full
    }
}
