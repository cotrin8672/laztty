use super::{PaneId, PanePlacement, PaneRect};
use kukaku::{LayoutNode, Rect, SplitOrientation};

pub(super) fn placements(layout: &LayoutNode<PaneId>, size: (u16, u16)) -> Vec<PanePlacement> {
    layout
        .compute_rects(Rect::sized(size.0, size.1))
        .into_iter()
        .map(|(id, rect)| PanePlacement {
            id,
            rect: PaneRect {
                w: rect
                    .w
                    .saturating_sub(u16::from(rect.right() < u32::from(size.0))),
                h: rect
                    .h
                    .saturating_sub(u16::from(rect.bottom() < u32::from(size.1))),
                ..rect
            },
        })
        .collect()
}

// kukaku owns divider selection/mutation. This adapter finds the chosen
// divider's extent so a configured resize count remains measured in cells.
pub(super) fn divider_delta(
    layout: &LayoutNode<PaneId>,
    id: PaneId,
    direction: kukaku::Direction,
    size: (u16, u16),
    cells: i32,
    nearest_axis: bool,
) -> Option<(kukaku::Direction, f32)> {
    let LayoutNode::Split {
        orientation,
        ratio,
        a,
        b,
    } = layout
    else {
        return None;
    };
    let in_a = a.contains_pane(id);
    if !in_a && !b.contains_pane(id) {
        return None;
    }
    let vertical = *orientation == SplitOrientation::Vertical;
    let mut child_size = size;
    let child_extent = if vertical {
        &mut child_size.0
    } else {
        &mut child_size.1
    };
    let extent = *child_extent;
    #[expect(
        clippy::cast_sign_loss,
        reason = "split ratio is clamped to a non-negative fraction of a u16 extent"
    )]
    let first = ((f32::from(extent) * ratio.get()).round() as u16).clamp(
        u16::from(extent > 1),
        extent.saturating_sub(u16::from(extent > 1)),
    );
    *child_extent = if in_a { first } else { extent - first };
    divider_delta(
        if in_a { a } else { b },
        id,
        direction,
        child_size,
        cells,
        nearest_axis,
    )
    .or_else(|| {
        let toward_b = matches!(
            direction,
            kukaku::Direction::Right | kukaku::Direction::Below
        );
        if *orientation != direction.orientation()
            || (!nearest_axis && in_a != toward_b)
            || extent <= 1
        {
            return None;
        }
        // Start from the divider's displayed cell. Accumulating fractions from
        // an odd-sized 50/50 split can otherwise skip a cell on repeated presses.
        let sign = if toward_b { 1.0 } else { -1.0 };
        let target = f32::from(first) + sign * cells as f32;
        let edge = match (vertical, in_a) {
            (true, true) => kukaku::Direction::Right,
            (true, false) => kukaku::Direction::Left,
            (false, true) => kukaku::Direction::Below,
            (false, false) => kukaku::Direction::Above,
        };
        let growth = if in_a { 1.0 } else { -1.0 };
        Some((edge, growth * (target / f32::from(extent) - ratio.get())))
    })
}
