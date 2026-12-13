#![forbid(unsafe_code)]

use super::{GridSpace, Terminal, placements::AnchorBase};
use std::ops::RangeInclusive;
use vte::{Params, Parser, Perform};

#[derive(Clone, Copy)]
pub(crate) enum RowCommand {
    ScrollUp(u16),
    ScrollDown(u16),
    Insert(u16),
    Delete(u16),
    ReverseIndex,
    Index,
}

impl RowCommand {
    pub(crate) fn parse(action: char, params: &Params) -> Option<Self> {
        let mut params = params.iter();
        let first = params.next().unwrap_or(&[0]);
        if first.len() != 1 || params.next().is_some() {
            return None;
        }
        let amount = first[0];
        Some(match action {
            'S' => Self::ScrollUp(amount),
            'T' => Self::ScrollDown(amount),
            'L' => Self::Insert(amount),
            'M' => Self::Delete(amount),
            _ => return None,
        })
    }

    pub(crate) fn with_implicit_count(self, implicit: bool) -> Self {
        if !implicit {
            return self;
        }
        match self {
            Self::ScrollUp(0) => Self::ScrollUp(1),
            Self::ScrollDown(0) => Self::ScrollDown(1),
            Self::Insert(0) => Self::Insert(1),
            Self::Delete(0) => Self::Delete(1),
            command => command,
        }
    }
}

struct Margins {
    rows: RangeInclusive<u16>,
    cols: RangeInclusive<u16>,
}

impl Perform for Margins {
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore || !intermediates.is_empty() {
            return;
        }
        let mut params = params.iter();
        let Some(start) = params.next() else { return };
        let Some(end) = params.next() else { return };
        let start = start[0].saturating_sub(1);
        let end = end[0].saturating_sub(1);
        match action {
            'r' => self.rows = start..=end,
            's' => self.cols = start..=end,
            _ => (),
        }
    }
}

impl Terminal {
    pub(crate) fn write_row_command(&mut self, data: &[u8], command: RowCommand) {
        let (final_byte, prefix) = data
            .split_last()
            .expect("CSI boundary includes the final byte");
        self.write(prefix);
        let alternate = self.native.alternate();
        if !self.anchors.iter().any(|anchor| {
            anchor.alternate == alternate && matches!(anchor.base, AnchorBase::Pinned { .. })
        }) {
            self.write(std::slice::from_ref(final_byte));
            return;
        }
        let Some(Margins { mut rows, cols }) = self.margins() else {
            self.write(std::slice::from_ref(final_byte));
            return;
        };

        let (delta, at_cursor) = match command {
            RowCommand::ScrollUp(count) => (-i32::from(count), false),
            RowCommand::ScrollDown(count) => (i32::from(count), false),
            RowCommand::Insert(count) => (i32::from(count), true),
            RowCommand::Delete(count) => (-i32::from(count), true),
            RowCommand::ReverseIndex => (1, true),
            RowCommand::Index => (-1, true),
        };
        // A normal-screen scroll starting at the top and spanning the full
        // width can retain rows in history. Let Ghostty move those pins.
        let width = self.native.cols();
        let full_width = *cols.start() == 0 && *cols.end() == width - 1;
        let moves_into_history = !alternate
            && matches!(command, RowCommand::Index | RowCommand::ScrollUp(_))
            && *rows.start() == 0
            && full_width;
        if delta == 0 || moves_into_history {
            self.write(std::slice::from_ref(final_byte));
            return;
        }
        if at_cursor {
            let (x, y) = self.native.cursor_position();
            if !cols.contains(&x)
                || !rows.contains(&y)
                || (matches!(command, RowCommand::ReverseIndex) && y != *rows.start())
                || (matches!(command, RowCommand::Index) && y != *rows.end())
            {
                self.write(std::slice::from_ref(final_byte));
                return;
            }
            if matches!(command, RowCommand::Insert(_) | RowCommand::Delete(_)) {
                rows = y..=*rows.end();
            }
        }

        // Some of Ghostty's in-place row edits keep their grid pins fixed or
        // clamp erased pins. Map affected anchors from the active points just
        // before the operation, and rebind in the resulting native grid.
        let affected: Vec<_> = self
            .anchors
            .iter()
            .filter(|anchor| anchor.alternate == alternate)
            .filter_map(|anchor| {
                let AnchorBase::Pinned { pin, column, .. } = &anchor.base else {
                    return None;
                };
                let point = pin.point(GridSpace::Active)?;
                let column = if alternate { *column } else { point.x };
                let current_row = u16::try_from(point.y).ok()?;
                if (full_width || cols.contains(&column)) && rows.contains(&current_row) {
                    let destination = u16::try_from(i32::from(current_row) + delta)
                        .ok()
                        .filter(|row| rows.contains(row));
                    Some((anchor.id, point.x, destination))
                } else {
                    None
                }
            })
            .collect();
        let might_write_selection = self.selection_intersects_active();
        self.vt_write(std::slice::from_ref(final_byte));
        self.invalidate_changed_selection(might_write_selection);
        let mut evicted = Vec::new();
        for anchor in self
            .anchors
            .iter_mut()
            .filter(|anchor| anchor.alternate == alternate)
        {
            let AnchorBase::Pinned {
                pin,
                last_row,
                following,
                ..
            } = &mut anchor.base
            else {
                continue;
            };
            if let Some(&(_, col, row)) = affected.iter().find(|(id, _, _)| *id == anchor.id) {
                let point = row.filter(|row| pin.move_active(&mut self.native, col, (*row).into()));
                let Some(row) = point else {
                    evicted.push(anchor.id);
                    continue;
                };
                *last_row = row.into();
            }
            if alternate {
                *following = Self::following_pin(pin, &self.native);
            }
        }
        self.evict_anchors(&evicted);
        self.reconcile();
    }

    fn margins(&self) -> Option<Margins> {
        let (cols, rows) = self.native.grid_size();
        let mut margins = Margins {
            cols: 0..=cols - 1,
            rows: 0..=rows - 1,
        };
        Parser::new().advance(&mut margins, &self.native.scrolling_region_bytes()?);
        Some(margins)
    }

    pub(super) fn margin_top(&self) -> Option<u16> {
        self.margins().map(|margins| *margins.rows.start())
    }
}
