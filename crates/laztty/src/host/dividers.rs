//! Pure geometry for dragging the boundaries between split panes and between
//! the tab sidebar and the pane cards. Both window kinds share it.

use laztty_render::Renderer;
use laztty_session::{Direction, PaneId, PanePlacement, PaneRect};

/// The divider beside `pane` that a drag moves: its right edge for
/// `Direction::Right`, its bottom edge for `Direction::Below`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SplitDrag {
    pub pane: PaneId,
    pub direction: Direction,
}

/// The divider under a body cell. Dividers occupy the cell just past a
/// pane's right or bottom edge.
pub(crate) fn split_at_cell(
    panes: &[PanePlacement],
    grid: (u16, u16),
    (col, row): (u16, u16),
) -> Option<SplitDrag> {
    panes.iter().find_map(|pane| {
        let rect = pane.rect;
        let direction = if u32::from(col) == rect.right()
            && col < grid.0
            && row >= rect.y
            && u32::from(row) < rect.bottom()
        {
            Direction::Right
        } else if u32::from(row) == rect.bottom()
            && row < grid.1
            && col >= rect.x
            && u32::from(col) < rect.right()
        {
            Direction::Below
        } else {
            return None;
        };
        Some(SplitDrag {
            pane: pane.id,
            direction,
        })
    })
}

/// Cells to move the dragged divider so it lands on the pointer's body cell.
pub(crate) fn split_delta(drag: SplitDrag, pane: PaneRect, (col, row): (i64, i64)) -> i32 {
    let delta = match drag.direction {
        Direction::Right => col - i64::from(pane.right()),
        _ => row - i64::from(pane.bottom()),
    };
    delta.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Client x of the sidebar boundary: the left edge of the pane cards.
fn sidebar_boundary(cols: u16, cell_width: u32, inset: u32) -> i64 {
    i64::from(cols) * i64::from(cell_width) + i64::from(inset)
}

/// Where the pointer grabbed the sidebar boundary, as its offset from the
/// boundary, when `x` is within `slop` pixels left of the sidebar's edge or in
/// the gap before the cards. The cards themselves stay with their panes.
/// `cols` is the displayed sidebar width.
pub(crate) fn sidebar_grab(
    x: i32,
    cols: u16,
    cell_width: u32,
    inset: u32,
    slop: u32,
) -> Option<i64> {
    if cols == 0 {
        return None;
    }
    let boundary = sidebar_boundary(cols, cell_width, inset);
    let edge = boundary - i64::from(inset);
    let x = i64::from(x);
    (x >= edge - i64::from(slop) && x < boundary.max(edge + 1)).then_some(x - boundary)
}

/// The sidebar width in columns that puts the boundary under the pointer,
/// keeping the offset at which it was grabbed. Not yet clamped to the window.
pub(crate) fn sidebar_columns_at(x: i32, grab: i64, cell_width: u32, inset: u32) -> i32 {
    let boundary = i64::from(x) - grab - i64::from(inset);
    let cols = (boundary as f64 / f64::from(cell_width.max(1))).round();
    cols.clamp(0., f64::from(u16::MAX)) as i32
}

/// The grab offset when the client point `x` is on the displayed sidebar's
/// boundary. `dpi` is the window's.
pub(crate) fn sidebar_grab_at(
    renderer: &Renderer,
    client_width: u32,
    dpi: u32,
    x: i32,
) -> Option<i64> {
    sidebar_grab(
        x,
        renderer.sidebar_columns_for(client_width),
        renderer.cell_size().0,
        renderer.card_inset(),
        grab_slop(dpi),
    )
}

/// Move the sidebar boundary under the pointer. True when the width changed.
pub(crate) fn drag_sidebar(renderer: &mut Renderer, client_width: u32, x: i32, grab: i64) -> bool {
    let cols = sidebar_columns_at(x, grab, renderer.cell_size().0, renderer.card_inset());
    renderer.resize_sidebar(cols, client_width)
}

/// Extra pixels around a boundary that still grab it, scaled for `dpi`.
pub(crate) fn grab_slop(dpi: u32) -> u32 {
    (4 * dpi).div_ceil(96)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: PaneId, x: u16, y: u16, w: u16, h: u16) -> PanePlacement {
        PanePlacement {
            id,
            rect: PaneRect { x, y, w, h },
        }
    }

    #[test]
    fn dividers_are_the_cells_between_panes_and_not_the_panes_or_the_grid_edge() {
        // 20x10 grid: pane 1 | pane 2 over pane 3, as `placements` leaves them.
        let panes = [
            pane(1, 0, 0, 9, 10),
            pane(2, 10, 0, 10, 4),
            pane(3, 10, 5, 10, 5),
        ];
        let hit = |col, row| split_at_cell(&panes, (20, 10), (col, row));
        assert_eq!(
            hit(9, 3),
            Some(SplitDrag {
                pane: 1,
                direction: Direction::Right
            })
        );
        assert_eq!(
            hit(12, 4),
            Some(SplitDrag {
                pane: 2,
                direction: Direction::Below
            })
        );
        assert_eq!(hit(8, 3), None);
        assert_eq!(hit(10, 3), None);
        // The last column has no neighbour, so the grid edge is not a divider.
        assert_eq!(hit(20, 3), None);
    }

    #[test]
    fn split_delta_targets_the_pointer_cell_in_both_directions() {
        let rect = PaneRect {
            x: 0,
            y: 2,
            w: 9,
            h: 6,
        };
        let drag = |direction| SplitDrag { pane: 1, direction };
        assert_eq!(split_delta(drag(Direction::Right), rect, (12, 0)), 3);
        assert_eq!(split_delta(drag(Direction::Right), rect, (4, 0)), -5);
        assert_eq!(split_delta(drag(Direction::Below), rect, (0, 8)), 0);
        assert_eq!(split_delta(drag(Direction::Below), rect, (0, 5)), -3);
    }

    #[test]
    fn sidebar_edge_grab_and_drag_keep_the_grab_offset_in_whole_columns() {
        // 24 columns of 10 px with a 14 px inset put the cards at x=254.
        assert_eq!(sidebar_grab(100, 24, 10, 14, 4), None);
        assert_eq!(sidebar_grab(235, 24, 10, 14, 4), None);
        assert_eq!(sidebar_grab(236, 24, 10, 14, 4), Some(-18));
        assert_eq!(sidebar_grab(253, 24, 10, 14, 4), Some(-1));
        assert_eq!(sidebar_grab(254, 24, 10, 14, 4), None);
        assert_eq!(sidebar_grab(250, 0, 10, 14, 4), None);
        // Grabbed on the boundary itself, then moved by 3.4 and 3.6 columns.
        assert_eq!(sidebar_columns_at(254, 0, 10, 14), 24);
        assert_eq!(sidebar_columns_at(254 + 34, 0, 10, 14), 27);
        assert_eq!(sidebar_columns_at(254 + 36, 0, 10, 14), 28);
        // A grab 2 px inside the boundary does not jump the width on press.
        assert_eq!(sidebar_columns_at(252, -2, 10, 14), 24);
        assert_eq!(sidebar_columns_at(-500, 0, 10, 14), 0);
    }

    #[test]
    fn grab_slop_scales_with_dpi() {
        assert_eq!((grab_slop(96), grab_slop(144), grab_slop(192)), (4, 6, 8));
    }
}
