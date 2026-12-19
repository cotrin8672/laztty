use super::{Anchor, AnchorBase, GridSpace, InlineTicket, Terminal};
use crate::{WebviewPlacement, WebviewState};
use std::collections::HashMap;

#[derive(Clone, Copy)]
struct Origin {
    col: i32,
    row: i32,
    fixed: bool,
    offset: (u16, u16),
}

impl Anchor {
    fn root_origin(&self, scroll_top: u64) -> Option<Origin> {
        let (col, row, fixed) = match &self.base {
            AnchorBase::Pinned { pin, column, .. } => {
                let point = pin.point(GridSpace::Screen)?;
                let col = if self.alternate { *column } else { point.x };
                let row = i64::from(point.y) - i64::try_from(scroll_top).ok()?;
                (col, i32::try_from(row).ok()?, false)
            }
            AnchorBase::Viewport { col, row } => (*col, i32::from(*row), true),
            AnchorBase::Relative(_) => return None,
        };
        Some(Origin {
            col: col.into(),
            row,
            fixed,
            offset: self.layout.offset,
        })
    }

    fn project(&self, roots: &HashMap<InlineTicket, Origin>) -> Option<WebviewPlacement> {
        let (origin, col, row, inherited) = match self.base {
            AnchorBase::Relative(relative) => {
                let origin = roots.get(&relative.parent)?;
                (
                    origin,
                    origin.col.checked_add(relative.col.into())?,
                    origin.row.checked_add(relative.row.into())?,
                    origin.offset,
                )
            }
            _ => {
                let origin = roots.get(&self.id)?;
                (origin, origin.col, origin.row, (0, 0))
            }
        };
        Some(WebviewPlacement {
            id: self.id.as_str().to_owned(),
            col,
            row,
            cols: self.extent.cols,
            rows: self.extent.rows,
            zindex: self.layout.zindex,
            offset_x: self.layout.offset.0,
            offset_y: self.layout.offset.1,
            parent_offset_x: inherited.0,
            parent_offset_y: inherited.1,
            viewport_fixed: origin.fixed,
            interactive: self.layout.interactive,
        })
    }
}

impl Terminal {
    #[cfg(test)]
    pub(crate) fn state(&self, id: InlineTicket) -> WebviewState {
        self.state_with_fraction(id, 0.)
    }

    pub(crate) fn state_with_fraction(&self, id: InlineTicket, fraction: f64) -> WebviewState {
        if !self.registrations.contains(&id) {
            return WebviewState::Unregistered;
        }
        if let Some(held) = &self.hold {
            return held.state(id, self.cell_size);
        }
        if !self.anchors.iter().any(|a| a.id == id) {
            return WebviewState::Unplaced;
        }
        if self.live_placements(fraction > 0.).iter().any(|view| {
            view.id == id.as_str()
                && view.intersects(self.native.grid_size(), self.cell_size, fraction)
        }) {
            WebviewState::Visible
        } else {
            WebviewState::Hidden
        }
    }

    #[cfg(test)]
    pub(crate) fn placements(&self) -> Vec<WebviewPlacement> {
        self.placements_with_overscan(false)
    }

    pub(crate) fn placements_with_overscan(&self, preceding: bool) -> Vec<WebviewPlacement> {
        if let Some(held) = &self.hold {
            held.placements(preceding)
        } else {
            self.live_placements(preceding)
        }
    }

    fn live_placements(&self, preceding: bool) -> Vec<WebviewPlacement> {
        if self.anchors.is_empty() {
            return Vec::new();
        }
        let alternate = self.native.alternate();
        let (cols, rows) = self.native.grid_size();
        let offset = self.native.scrollbar().offset;
        let active = self.anchors.iter().filter(|a| a.alternate == alternate);
        // A root may be entirely clipped or newer than its children. Resolve
        // all raw origins on this screen before testing any intersection.
        let roots: HashMap<_, _> = active
            .clone()
            .filter_map(|a| Some((a.id, a.root_origin(offset)?)))
            .collect();
        let mut visible: Vec<_> = active
            .filter_map(|a| {
                let view = a.project(&roots)?;
                view.candidate(cols, rows, preceding)
                    .then_some((a.mount_seq, view))
            })
            .collect();
        visible.sort_by_key(|(seq, view)| (view.zindex, *seq));
        visible.into_iter().map(|(_, view)| view).collect()
    }
}
