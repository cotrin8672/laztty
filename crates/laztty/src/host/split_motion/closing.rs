use super::{
    DividerMotion, Frame, GridPlacement, PaneId, PaneMotion, PanePlacement, PixelRect,
    SplitAnimation, SplitFrame, divider_joins, subdivision,
};
use std::sync::Arc;

impl SplitAnimation {
    pub(crate) fn close(
        before: &[PanePlacement],
        after: &[PanePlacement],
        body: GridPlacement,
        cell: (u32, u32),
        prior: Option<&SplitFrame>,
        cards: bool,
        mut capture: impl FnMut(PaneId) -> Option<Frame>,
    ) -> Option<Self> {
        if before.len() != after.len() + 1 || cell.0 == 0 || cell.1 == 0 {
            return None;
        }
        let retiring = *before
            .iter()
            .find(|pane| !after.iter().any(|next| pane.id == next.id))?;
        let survivors: Vec<_> = after
            .iter()
            .map(|next| {
                before
                    .iter()
                    .find(|pane| pane.id == next.id)
                    .map(|pane| (pane, next))
            })
            .collect::<Option<_>>()?;
        let pixels = |pane: &PanePlacement| PixelRect::of(body, pane.rect, cell);
        let changed = survivors.iter().filter(|(old, next)| old.rect != next.rect);
        let sibling_from = enclosing(changed.clone().map(|(old, _)| pixels(old)))?;
        let sibling_to = enclosing(changed.map(|(_, next)| pixels(next)))?;
        let retiring_rect = pixels(&retiring);
        let (axis, at_start) = merge_side(retiring_rect, sibling_from, sibling_to, cell)?;
        let edge = if at_start {
            retiring_rect.start[axis]
        } else {
            retiring_rect.end[axis]
        };
        let prior =
            prior.filter(|frame| frame.body == body && frame.cell == cell && frame.cards == cards);
        let current = |id| prior.and_then(|frame| frame.displayed_pane(id));
        let retired_from = current(retiring.id).map_or(retiring_rect, |pane| pane.rect);
        let retired_source = current(retiring.id)
            .and_then(|pane| pane.source.clone())
            .or_else(|| capture(retiring.id).map(Arc::new))?;
        let mut retired_to = retired_from;
        retired_to.start[axis] = edge;
        retired_to.end[axis] = edge;
        if cards {
            let cross = 1 - axis;
            let center = (retired_from.start[cross] + retired_from.end[cross]) / 2;
            retired_to.start[cross] = center;
            retired_to.end[cross] = center;
        }

        let mut panes = Vec::with_capacity(before.len());
        for (old, next) in survivors {
            let changed = old.rect != next.rect;
            let displayed = current(old.id);
            if !changed && displayed.is_none() {
                continue;
            }
            let mut source = displayed.and_then(|pane| pane.source.clone());
            if changed && source.is_none() {
                source = Some(Arc::new(capture(old.id)?));
            }
            panes.push(PaneMotion {
                id: old.id,
                from: displayed.map_or_else(|| pixels(old), |pane| pane.rect),
                to: pixels(next),
                source,
            });
        }
        panes.push(PaneMotion {
            id: retiring.id,
            from: retired_from,
            to: retired_to,
            source: Some(retired_source),
        });

        let divider = (!cards)
            .then(|| subdivision(after, before))
            .flatten()
            .map(|old| {
                let from = PixelRect::of(body, old.divider, cell);
                let mut to = from;
                to.start[axis] = edge;
                to.end[axis] = edge;
                DividerMotion {
                    from,
                    to,
                    rect: old.divider,
                    axis,
                    joins: divider_joins(old.divider, axis, before, &[]),
                }
            });
        Some(Self {
            body,
            cell,
            cards,
            panes,
            dividers: divider.into_iter().collect(),
            retiring: Some(retiring),
        })
    }
}

fn enclosing(mut rects: impl Iterator<Item = PixelRect>) -> Option<PixelRect> {
    let first = rects.next()?;
    Some(rects.fold(first, |bounds, rect| PixelRect {
        start: std::array::from_fn(|axis| bounds.start[axis].min(rect.start[axis])),
        end: std::array::from_fn(|axis| bounds.end[axis].max(rect.end[axis])),
    }))
}

// Closing one leaf gives its space and divider to its sibling subtree.
// Unrelated changes in the pane set must not be animated as a close.
fn merge_side(
    outgoing: PixelRect,
    before: PixelRect,
    after: PixelRect,
    cell: (u32, u32),
) -> Option<(usize, bool)> {
    [cell.0, cell.1]
        .into_iter()
        .enumerate()
        .find_map(|(axis, gap)| {
            let cross = 1 - axis;
            if outgoing.start[cross] != before.start[cross]
                || outgoing.end[cross] != before.end[cross]
                || before.start[cross] != after.start[cross]
                || before.end[cross] != after.end[cross]
            {
                return None;
            }
            let gap = i64::from(gap);
            if outgoing.start[axis] == after.start[axis]
                && outgoing.end[axis] + gap == before.start[axis]
                && before.end[axis] == after.end[axis]
            {
                Some((axis, true))
            } else if outgoing.end[axis] == after.end[axis]
                && before.end[axis] + gap == outgoing.start[axis]
                && before.start[axis] == after.start[axis]
            {
                Some((axis, false))
            } else {
                None
            }
        })
}
