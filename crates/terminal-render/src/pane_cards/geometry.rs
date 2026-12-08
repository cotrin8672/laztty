use super::{Card, CardStyle};
use crate::{
    PaneFocus, SplitLayers,
    background::{BackgroundStyle, pane_rgb},
};
use laztty_core::Rgb;

struct Pane {
    bounds: [u32; 4],
    color: Rgb,
    active: bool,
}

pub(super) fn append_cards(
    cards: &mut Vec<Card>,
    style: BackgroundStyle,
    card_style: CardStyle,
    focus: Option<&PaneFocus>,
    split: SplitLayers<'_>,
) {
    let (width, height) = style.placement.viewport;
    let limit = [width, height.min(card_style.bottom)];
    let content_limit = limit.map(|v| v.saturating_sub(card_style.inset));
    let pane = |[x, y, w, h]: [u32; 4], color, active| {
        let right = x.saturating_add(w).min(content_limit[0]);
        let bottom = y.saturating_add(h).min(content_limit[1]);
        (x < right && y < bottom).then_some(Pane {
            bounds: [x, y, right, bottom],
            color,
            active,
        })
    };
    let mut steady = Vec::new();
    if let Some(focus) = focus.filter(|focus| !focus.backgrounds.is_empty()) {
        steady.extend(focus.backgrounds.iter().filter_map(|background| {
            let [x, y, cols, rows] = background.rect;
            let size = (
                cols.min(style.grid_size.0.saturating_sub(x)),
                rows.min(style.grid_size.1.saturating_sub(y)),
            );
            let placement = style.placement.at_cell((x, y), style.cell_size);
            pane(
                placement.clip_grid(size, style.cell_size)?,
                background.color,
                background.rect == focus.active,
            )
        }));
    } else if let Some(clip) = style.placement.clip_grid(style.grid_size, style.cell_size) {
        steady.extend(pane(clip, style.color, true));
    }
    let moving: Vec<_> = split
        .backgrounds
        .iter()
        .filter_map(|background| pane(background.clip, background.color, background.active))
        .collect();
    let panes = if split.backgrounds.is_empty() {
        &steady
    } else {
        &moving
    };

    let margin = CardStyle::pixels(3, card_style.dpi);
    let gutter = CardStyle::pixels(6, card_style.dpi);
    let separator = [style.cell_size.0, style.cell_size.1];
    let padding: Vec<_> = panes
        .iter()
        .map(|pane| {
            // Unchanged panes retain the steady layout's padding while other cards move.
            let neighbors = if steady.iter().any(|steady| steady.bounds == pane.bounds) {
                &steady
            } else {
                panes
            };
            facing_padding(pane.bounds, neighbors, margin, gutter, separator)
        })
        .collect();
    let radius = CardStyle::pixels(8, card_style.dpi) as f32;
    let alpha = 0.60 * style.opacity + 0.40;
    let base = style.clear_color();
    let base = [base.r, base.g, base.b, base.a].map(|v| v as f32);
    for (index, pane) in panes.iter().enumerate() {
        let pad = separated_padding(index, panes, &padding);
        let [x, y, right, bottom] = pane.bounds;
        let outer = [
            x.saturating_sub(pad[0]),
            y.saturating_sub(pad[1]),
            right.saturating_add(pad[2]).min(limit[0]),
            bottom.saturating_add(pad[3]).min(limit[1]),
        ];
        let content = pane.bounds.map(|v| v as f32);
        let bounds = outer.map(|v| v as f32);
        let x_pad = (content[0] - bounds[0]).min(bounds[2] - content[2]);
        let y_pad = (content[1] - bounds[1]).min(bounds[3] - content[3]);
        // Keep the logical pane's corners inside the rounded shape even as the gap opens.
        let corner_safe = x_pad + y_pad + (2. * x_pad * y_pad).sqrt();
        let half_side = 0.5 * (bounds[2] - bounds[0]).min(bounds[3] - bounds[1]);
        let [r, g, b] = pane_rgb(pane.color, pane.active).map(|v| (0.80 * v + 0.072) * alpha);
        cards.push(Card {
            quad: [
                2. * bounds[0] / width as f32 - 1.,
                1. - 2. * bounds[1] / height as f32,
                2. * bounds[2] / width as f32 - 1.,
                1. - 2. * bounds[3] / height as f32,
            ],
            bounds,
            content,
            fill: [r, g, b, alpha],
            base,
            glow: card_style
                .glow
                .filter(|_| pane.active)
                .map_or([0.; 4], |c| {
                    [
                        f32::from(c.r) / 255.,
                        f32::from(c.g) / 255.,
                        f32::from(c.b) / 255.,
                        CardStyle::pixels(4, card_style.dpi).max(1) as f32,
                    ]
                }),
            radius: radius.min(half_side).min(corner_safe),
        });
    }
}

fn facing_padding(
    bounds: [u32; 4],
    panes: &[Pane],
    margin: u32,
    gutter: u32,
    separator: [u32; 2],
) -> [u32; 4] {
    let mut nearest = [u32::MAX; 4];
    for other in panes {
        let other = other.bounds;
        for axis in 0..2 {
            let cross = 1 - axis;
            if bounds[cross + 2] <= other[cross] || other[cross + 2] <= bounds[cross] {
                continue;
            }
            if let Some(gap) = bounds[axis].checked_sub(other[axis + 2]) {
                nearest[axis] = nearest[axis].min(gap);
            }
            if let Some(gap) = other[axis].checked_sub(bounds[axis + 2]) {
                nearest[axis + 2] = nearest[axis + 2].min(gap);
            }
        }
    }
    std::array::from_fn(|edge| {
        if nearest[edge] <= separator[edge % 2] {
            let available = nearest[edge].saturating_sub(gutter);
            // Give one side the remainder so odd separator sizes retain the same gutter.
            (available + u32::from(edge < 2)) / 2
        } else {
            margin
        }
    })
}

fn separated_padding(index: usize, panes: &[Pane], padding: &[[u32; 4]]) -> [u32; 4] {
    let bounds = panes[index].bounds;
    let own = padding[index];
    let mut safe = own;
    for (other, pad) in panes.iter().zip(padding) {
        let other = other.bounds;
        for axis in 0..2 {
            let cross = 1 - axis;
            let end = cross + 2;
            // The facing edges of diagonal panes may still meet once padded.
            if bounds[end].saturating_add(own[end]) <= other[cross].saturating_sub(pad[cross])
                || other[end].saturating_add(pad[end]) <= bounds[cross].saturating_sub(own[cross])
            {
                continue;
            }
            if let Some(gap) = bounds[axis].checked_sub(other[axis + 2]) {
                safe[axis] = safe[axis].min(gap.saturating_sub(1).div_ceil(2));
            }
            if let Some(gap) = other[axis].checked_sub(bounds[axis + 2]) {
                safe[axis + 2] = safe[axis + 2].min(gap.saturating_sub(1) / 2);
            }
        }
    }
    safe
}
