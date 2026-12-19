use laztty_geometry::ExtentRect;
use laztty_render::GridPlacement;
use laztty_session::{PaneId, PanePlacement, PaneRect};
use laztty_terminal_api::Frame;
use std::sync::Arc;

mod closing;
#[cfg(test)]
pub(crate) mod tests;

/// Client-pixel coordinates. The content origin stays independent of clipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PanePixels {
    pub origin: (i32, i32),
    pub clip: Option<ExtentRect>,
}

impl PanePixels {
    /// A retained source frame can show different text at the same cell after
    /// terminal reflow. Its owner can be focused, but its cells cannot be sent
    /// to the live terminal until the transition has completed.
    pub(crate) fn live_terminal(
        split: Option<&SplitFrame>,
        pane: PanePlacement,
        body: GridPlacement,
        cell: (u32, u32),
    ) -> Option<Self> {
        if split.is_some_and(|frame| frame.is_source(pane.id)) {
            return None;
        }
        Some(Self::displayed(split, pane, body, cell))
    }

    pub(crate) fn displayed(
        split: Option<&SplitFrame>,
        pane: PanePlacement,
        body: GridPlacement,
        cell: (u32, u32),
    ) -> Self {
        split
            .and_then(|frame| frame.pane(pane.id))
            .unwrap_or_else(|| Self::for_placement(body, pane.rect, cell))
    }

    pub(crate) fn for_placement(body: GridPlacement, rect: PaneRect, cell: (u32, u32)) -> Self {
        let grid = body.at_cell((rect.x, rect.y), cell);
        Self {
            origin: grid.origin,
            clip: grid.clip_grid((rect.w, rect.h), cell),
        }
    }

    pub(crate) fn contains(self, (x, y): (i32, i32)) -> bool {
        self.clip.is_some_and(|clip| {
            let (left, top) = (i64::from(clip.x), i64::from(clip.y));
            (left..left + i64::from(clip.width)).contains(&i64::from(x))
                && (top..top + i64::from(clip.height)).contains(&i64::from(y))
        })
    }
}

#[derive(Clone, Copy)]
struct PixelRect {
    start: [i64; 2],
    end: [i64; 2],
}

impl PixelRect {
    fn of(body: GridPlacement, rect: PaneRect, cell: (u32, u32)) -> Self {
        let (x, y) = (i32::from(rect.x), i32::from(rect.y));
        let (left, top) = body.cell_pixel((x, y), cell);
        let (right, bottom) = body.cell_pixel((x + i32::from(rect.w), y + i32::from(rect.h)), cell);
        Self {
            start: [left, top],
            end: [right, bottom],
        }
    }

    fn sample(self, target: Self, progress: f64) -> Self {
        let lerp = |from: i64, to: i64| from + ((to - from) as f64 * progress).round() as i64;
        Self {
            start: std::array::from_fn(|axis| lerp(self.start[axis], target.start[axis])),
            end: std::array::from_fn(|axis| lerp(self.end[axis], target.end[axis])),
        }
    }

    fn pixels(self, viewport: (u32, u32)) -> PanePixels {
        let [left, top] = self.start.map(|v| v.max(0));
        let right = self.end[0].min(i64::from(viewport.0));
        let bottom = self.end[1].min(i64::from(viewport.1));
        let clip = (right > left && bottom > top)
            .then(|| {
                Some(ExtentRect {
                    x: u32::try_from(left).ok()?,
                    y: u32::try_from(top).ok()?,
                    width: u32::try_from(right - left).ok()?,
                    height: u32::try_from(bottom - top).ok()?,
                })
            })
            .flatten();
        PanePixels {
            origin: (
                i32::try_from(self.start[0]).unwrap_or(i32::MAX),
                i32::try_from(self.start[1]).unwrap_or(i32::MAX),
            ),
            clip,
        }
    }
}

struct PaneMotion {
    id: PaneId,
    from: PixelRect,
    to: PixelRect,
    source: Option<Arc<Frame>>,
}

#[derive(Clone, Copy)]
struct DividerMotion {
    from: PixelRect,
    to: PixelRect,
    rect: PaneRect,
    axis: usize,
    joins: [DividerJoin; 2],
}

#[derive(Clone, Copy)]
enum DividerJoin {
    None,
    Fixed,
    Moving(usize),
}

/// A pane opening or closing from the last displayed frame to the new layout.
pub(crate) struct SplitAnimation {
    body: GridPlacement,
    cell: (u32, u32),
    cards: bool,
    panes: Vec<PaneMotion>,
    dividers: Vec<DividerMotion>,
    retiring: Option<PanePlacement>,
}

pub(crate) struct SplitFrame {
    body: GridPlacement,
    cell: (u32, u32),
    cards: bool,
    panes: Vec<DisplayedPane>,
    dividers: Vec<DividerMotion>,
    retiring: Option<(PanePlacement, f32)>,
}

struct DisplayedPane {
    id: PaneId,
    rect: PixelRect,
    source: Option<Arc<Frame>>,
}

pub(super) struct DividerPixels {
    pub pixels: PanePixels,
    pub stroke_clip: [u32; 4],
    pub vertical: bool,
}

impl SplitAnimation {
    #[cfg(test)]
    pub(crate) fn new(
        before: &[PanePlacement],
        after: &[PanePlacement],
        body: GridPlacement,
        cell: (u32, u32),
        prior: Option<&SplitFrame>,
        capture: impl FnOnce(PaneId) -> Option<Frame>,
    ) -> Option<Self> {
        Self::new_with_cards(before, after, body, cell, prior, false, capture)
    }

    pub(crate) fn new_with_cards(
        before: &[PanePlacement],
        after: &[PanePlacement],
        body: GridPlacement,
        cell: (u32, u32),
        prior: Option<&SplitFrame>,
        cards: bool,
        capture: impl FnOnce(PaneId) -> Option<Frame>,
    ) -> Option<Self> {
        let Subdivision {
            source,
            first,
            second,
            divider,
            axis,
        } = subdivision(before, after)?;
        if cell.0 == 0 || cell.1 == 0 {
            return None;
        }
        let prior =
            prior.filter(|frame| frame.body == body && frame.cell == cell && frame.cards == cards);
        let current_source = prior.and_then(|frame| frame.displayed_pane(source.id));
        let source_rect =
            current_source.map_or_else(|| PixelRect::of(body, source.rect, cell), |pane| pane.rect);
        let source_frame = current_source
            .and_then(|pane| pane.source.clone())
            .or_else(|| capture(source.id).map(Arc::new))?;
        let edge = if first.id == source.id {
            source_rect.end[axis]
        } else {
            source_rect.start[axis]
        };
        let mut first_from = source_rect;
        first_from.end[axis] = edge;
        let mut second_from = source_rect;
        second_from.start[axis] = edge;
        let mut divider_from = first_from;
        divider_from.start[axis] = edge;
        if cards {
            // The opening pane grows out of the freed edge and expands around
            // its center on the perpendicular axis. The retained pane and the
            // divider still share the same moving edge across the full parent.
            let opening = if first.id == source.id {
                &mut second_from
            } else {
                &mut first_from
            };
            let cross = 1 - axis;
            let center = opening.start[cross] + (opening.end[cross] - opening.start[cross]) / 2;
            opening.start[cross] = center;
            opening.end[cross] = center;
        }

        let mut panes: Vec<_> = prior
            .into_iter()
            .flat_map(|frame| &frame.panes)
            .filter(|pane| pane.id != source.id)
            .filter_map(|pane| {
                let target = after.iter().find(|target| target.id == pane.id)?;
                Some(PaneMotion {
                    id: pane.id,
                    from: pane.rect,
                    to: PixelRect::of(body, target.rect, cell),
                    source: pane.source.clone(),
                })
            })
            .collect();
        panes.extend(
            [(first, first_from), (second, second_from)].map(|(pane, from)| PaneMotion {
                id: pane.id,
                from,
                to: PixelRect::of(body, pane.rect, cell),
                source: (pane.id == source.id).then(|| Arc::clone(&source_frame)),
            }),
        );
        let mut dividers = prior.map_or_else(Vec::new, |frame| frame.dividers.clone());
        let joins = divider_joins(divider, axis, before, &dividers);
        dividers.push(DividerMotion {
            from: divider_from,
            to: PixelRect::of(body, divider, cell),
            rect: divider,
            axis,
            joins,
        });
        Some(Self {
            body,
            cell,
            cards,
            panes,
            dividers,
            retiring: None,
        })
    }

    pub(crate) fn sample(&self, progress: f64) -> SplitFrame {
        let progress = progress.clamp(0., 1.);
        let panes = self
            .panes
            .iter()
            .map(|pane| DisplayedPane {
                id: pane.id,
                rect: pane.from.sample(pane.to, progress),
                source: pane.source.clone(),
            })
            .collect();
        let dividers = self
            .dividers
            .iter()
            .map(|divider| DividerMotion {
                from: divider.from.sample(divider.to, progress),
                ..*divider
            })
            .collect();
        SplitFrame {
            body: self.body,
            cell: self.cell,
            cards: self.cards,
            panes,
            dividers,
            retiring: self.retiring.map(|pane| (pane, (1. - progress) as f32)),
        }
    }
}

impl SplitFrame {
    fn displayed_pane(&self, id: PaneId) -> Option<&DisplayedPane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    pub(crate) fn pane(&self, id: PaneId) -> Option<PanePixels> {
        Some(self.displayed_pane(id)?.rect.pixels(self.body.viewport))
    }

    pub(crate) fn is_source(&self, id: PaneId) -> bool {
        self.source_frame(id).is_some()
    }

    pub(crate) fn retained_source_at(&self, point: (i32, i32)) -> Option<PaneId> {
        self.panes.iter().find_map(|pane| {
            (self
                .retiring
                .is_none_or(|(outgoing, _)| outgoing.id != pane.id)
                && pane.source.is_some()
                && pane.rect.pixels(self.body.viewport).contains(point))
            .then_some(pane.id)
        })
    }

    pub(super) fn retiring_pane(&self) -> Option<(PanePlacement, &Frame, f32)> {
        let (pane, opacity) = self.retiring?;
        Some((pane, self.source_frame(pane.id)?, opacity))
    }

    pub(crate) fn contains(&self, point: (i32, i32)) -> bool {
        self.panes
            .iter()
            .any(|pane| pane.rect.pixels(self.body.viewport).contains(point))
            || self.dividers.iter().any(|divider| {
                divider.from.pixels(self.body.viewport).contains(point)
                    // Reserve the divider hit area while the opening card
                    // exposes the backdrop above and below its current bounds.
                    || (self.cards
                        && PixelRect::of(self.body, divider.rect, self.cell)
                            .pixels(self.body.viewport)
                            .contains(point))
            })
    }

    pub(crate) fn source_frame(&self, id: PaneId) -> Option<&Frame> {
        self.displayed_pane(id)?.source.as_deref()
    }

    pub(super) fn divider_cell(&self, col: u16, row: u16) -> bool {
        self.dividers
            .iter()
            .any(|divider| contains_cell(divider.rect, [col, row]))
    }

    pub(super) fn dividers(&self) -> impl Iterator<Item = DividerPixels> + '_ {
        self.dividers.iter().filter_map(|divider| {
            let mut pixels = divider.from.pixels(self.body.viewport);
            pixels.clip?;
            let cell = [self.cell.0, self.cell.1];
            let extent = |axis: usize| -> u32 {
                u32::try_from(divider.from.end[axis].abs_diff(divider.from.start[axis]))
                    .unwrap_or(0)
            };
            let axis = divider.axis;
            let offset = (i64::from(extent(axis)) - i64::from(cell[axis])) / 2;
            let mut origin = [pixels.origin.0, pixels.origin.1];
            origin[axis] = (i64::from(origin[axis]) + offset) as i32;
            pixels.origin = (origin[0], origin[1]);
            // Join a perpendicular divider at its center without moving the layout's clip.
            let along = 1 - axis;
            let half_cell = i64::from(cell[along].div_ceil(2));
            let mut stroke = divider.from;
            for (index, join) in divider.joins.into_iter().enumerate() {
                let edge = if index == 0 {
                    &mut stroke.start[along]
                } else {
                    &mut stroke.end[along]
                };
                match join {
                    DividerJoin::None => {}
                    DividerJoin::Fixed => *edge += if index == 0 { -half_cell } else { half_cell },
                    DividerJoin::Moving(other) => {
                        let neighbor = self.dividers[other].from;
                        if neighbor.start[along] < neighbor.end[along] {
                            *edge =
                                (neighbor.start[along] + neighbor.end[along]) / 2 + index as i64;
                        }
                    }
                }
            }
            Some(DividerPixels {
                pixels,
                stroke_clip: stroke.pixels(self.body.viewport).clip?.as_array(),
                vertical: axis == 0,
            })
        })
    }
}

fn contains_cell(rect: PaneRect, [col, row]: [u16; 2]) -> bool {
    (rect.x..rect.x.saturating_add(rect.w)).contains(&col)
        && (rect.y..rect.y.saturating_add(rect.h)).contains(&row)
}

fn divider_joins(
    rect: PaneRect,
    axis: usize,
    panes: &[PanePlacement],
    moving: &[DividerMotion],
) -> [DividerJoin; 2] {
    let along = 1 - axis;
    let origin = [rect.x, rect.y];
    let start = origin[along];
    let extent = [rect.w, rect.h][along];
    let limit = panes
        .iter()
        .map(|pane| {
            [
                pane.rect.x.saturating_add(pane.rect.w),
                pane.rect.y.saturating_add(pane.rect.h),
            ][along]
        })
        .max()
        .unwrap_or(0);
    [start.checked_sub(1), start.checked_add(extent)].map(|position| {
        let Some(position) = position.filter(|&p| p < limit) else {
            return DividerJoin::None;
        };
        let mut cell = origin;
        cell[along] = position;
        if let Some(other) = moving
            .iter()
            .position(|d| d.axis == along && contains_cell(d.rect, cell))
        {
            DividerJoin::Moving(other)
        } else if panes.iter().any(|pane| contains_cell(pane.rect, cell)) {
            DividerJoin::None
        } else {
            DividerJoin::Fixed
        }
    })
}

struct Subdivision<'a> {
    source: &'a PanePlacement,
    first: &'a PanePlacement,
    second: &'a PanePlacement,
    divider: PaneRect,
    axis: usize,
}

fn subdivision<'a>(
    before: &'a [PanePlacement],
    after: &'a [PanePlacement],
) -> Option<Subdivision<'a>> {
    if after.len() != before.len() + 1 {
        return None;
    }
    let mut added = after
        .iter()
        .filter(|pane| !before.iter().any(|old| old.id == pane.id));
    let new = added.next()?;
    if added.next().is_some() {
        return None;
    }
    let mut resized = before.iter().filter_map(|old| {
        after
            .iter()
            .find(|pane| pane.id == old.id && pane.rect != old.rect)
            .map(|pane| (old, pane))
    });
    let (source, kept) = resized.next()?;
    if resized.next().is_some() {
        return None;
    }
    let mut panes = [kept, new];
    panes.sort_by_key(|pane| (pane.rect.y, pane.rect.x));
    let [first, second] = panes;
    let (a, b, parent) = (first.rect, second.rect, source.rect);
    if a.x == parent.x
        && a.y == parent.y
        && b.y == a.y
        && a.h == parent.h
        && b.h == a.h
        && u32::from(a.x) + u32::from(a.w) + 1 == u32::from(b.x)
        && u32::from(b.x) + u32::from(b.w) == u32::from(parent.x) + u32::from(parent.w)
    {
        Some(Subdivision {
            source,
            first,
            second,
            divider: PaneRect {
                x: b.x - 1,
                w: 1,
                ..parent
            },
            axis: 0,
        })
    } else if a.x == parent.x
        && a.y == parent.y
        && b.x == a.x
        && a.w == parent.w
        && b.w == a.w
        && u32::from(a.y) + u32::from(a.h) + 1 == u32::from(b.y)
        && u32::from(b.y) + u32::from(b.h) == u32::from(parent.y) + u32::from(parent.h)
    {
        Some(Subdivision {
            source,
            first,
            second,
            divider: PaneRect {
                y: b.y - 1,
                h: 1,
                ..parent
            },
            axis: 1,
        })
    } else {
        None
    }
}
