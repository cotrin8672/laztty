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
    bounds: Rect,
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
    let in_b = b.contains_pane(id);
    if !in_a && !in_b {
        return None;
    }
    let vertical = *orientation == SplitOrientation::Vertical;
    let extent = if vertical { bounds.w } else { bounds.h };
    let first = ((f32::from(extent) * ratio.get()).round() as u16).clamp(
        u16::from(extent > 1),
        extent.saturating_sub(u16::from(extent > 1)),
    );
    let child_bounds = if vertical {
        if in_a {
            Rect::new(bounds.x, bounds.y, first, bounds.h)
        } else {
            Rect::new(
                bounds.x.saturating_add(first),
                bounds.y,
                extent - first,
                bounds.h,
            )
        }
    } else if in_a {
        Rect::new(bounds.x, bounds.y, bounds.w, first)
    } else {
        Rect::new(
            bounds.x,
            bounds.y.saturating_add(first),
            bounds.w,
            extent - first,
        )
    };
    divider_delta(
        if in_a { a } else { b },
        id,
        direction,
        child_bounds,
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
