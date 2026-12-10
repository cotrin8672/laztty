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
    opacity: f32,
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
    let pane = |[x, y, w, h]: [u32; 4], color, active, opacity| {
        let right = x.saturating_add(w).min(content_limit[0]);
        let bottom = y.saturating_add(h).min(content_limit[1]);
        (x < right && y < bottom).then_some(Pane {
            bounds: [x, y, right, bottom],
            color,
            active,
            opacity,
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
                1.,
            )
        }));
    } else if let Some(clip) = style.placement.clip_grid(style.grid_size, style.cell_size) {
        steady.extend(pane(clip, style.color, true, 1.));
    }
    let moving: Vec<_> = split
        .backgrounds
        .iter()
        .filter_map(|background| {
            let opacity = split
                .fading
                .filter(|fade| fade.clip == background.clip)
                .map_or(1., |fade| fade.opacity);
            pane(
                background.clip,
                background.color,
                background.active,
                opacity,
            )
        })
        .collect();
    let panes = if split.backgrounds.is_empty() {
        &steady
    } else {
        &moving
    };

    let margin = CardStyle::margin(card_style.dpi);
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
    // The grid holds whole cells, so up to a cell less one pixel remains past its
    // last row and column. Cards on those edges absorb it, leaving the same
    // backdrop gap at every outer edge instead of a band above the footer.
    let grid_end = style
        .placement
        .clip_grid(style.grid_size, style.cell_size)
        .map(|[x, y, w, h]| [(x + w).min(content_limit[0]), (y + h).min(content_limit[1])]);
    let outer_end = limit.map(|v| v.saturating_sub(card_style.top_gutter()));
    let aperture_top = card_style.aperture_top();
    let radius = CardStyle::pixels(10, card_style.dpi) as f32;
    // Composite a single darker tint over the pane's themed workspace color.
    // At zero opacity the gutters reveal DWM directly and the pane only adds the tint.
    const TINT_OPACITY: f32 = 0.16;
    const TINT_SHADE: f32 = 0.75;
    let alpha = TINT_OPACITY + (1. - TINT_OPACITY) * style.opacity;
    let color_weight = TINT_OPACITY * TINT_SHADE + (1. - TINT_OPACITY) * style.opacity;
    let base = style.clear_color();
    let base = [base.r, base.g, base.b, base.a].map(|v| v as f32);
    for (index, pane) in panes.iter().enumerate() {
        let pad = separated_padding(index, panes, &padding);
        let [x, y, right, bottom] = pane.bounds;
        let mut outer = [
            x.saturating_sub(pad[0]),
            y.saturating_sub(pad[1]),
            right.saturating_add(pad[2]).min(limit[0]),
            bottom.saturating_add(pad[3]).min(limit[1]),
        ];
        if let Some(end) = grid_end {
            for axis in 0..2 {
                if pane.bounds[axis + 2] >= end[axis] {
                    outer[axis + 2] = outer[axis + 2].max(outer_end[axis]);
                }
            }
        }
        let content = pane.bounds.map(|v| v as f32);
        let original_bounds = outer.map(|v| v as f32);
        let x_pad = (content[0] - original_bounds[0]).min(original_bounds[2] - content[2]);
        let y_pad = (content[1] - original_bounds[1]).min(original_bounds[3] - content[3]);
        // Keep the logical pane's corners inside the rounded shape even as the gap opens.
        // Derive corner_safe from the original outer bounds so advancing the top aperture
        // past content[1] does not produce a negative y_pad or collapse the card radius.
        let corner_safe = x_pad + y_pad + (2. * x_pad * y_pad).sqrt();
        if aperture_top > 0 {
            outer[1] = outer[1].max(aperture_top);
            if outer[1] >= outer[3] {
                continue;
            }
        }
        let bounds = outer.map(|v| v as f32);
        let half_side = 0.5 * (bounds[2] - bounds[0]).min(bounds[3] - bounds[1]);
        let [r, g, b] = pane_rgb(pane.color, pane.active).map(|v| v * color_weight);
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
                        card_style.dpi as f32 / 96.,
                    ]
                }),
            radius: radius.min(half_side).min(corner_safe),
            opacity: pane.opacity,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GridPlacement, PaneBackground};

    const CELL: (u32, u32) = (9, 19);
    const INSET: u32 = 14;
    const FOOTER: u32 = 19;

    /// Four columns and three rows at 96 DPI, with spare pixels past the grid.
    fn cards_with_overlay(
        extra: (u32, u32),
        top: i32,
        focus: Option<&PaneFocus>,
        chrome_overlay: u32,
    ) -> Vec<Card> {
        let width = 2 * INSET + 4 * CELL.0 + extra.0;
        let height = 1 + 2 * INSET + 3 * CELL.1 + FOOTER + extra.1;
        let style = BackgroundStyle {
            color: Rgb {
                r: 10,
                g: 20,
                b: 30,
            },
            opacity: 0.5,
            placement: GridPlacement {
                viewport: (width, height),
                origin: (INSET as i32, top),
            },
            grid_size: (4, 3),
            cell_size: CELL,
            chrome_overlay,
            cards: None,
        };
        let card_style = CardStyle {
            dpi: 96,
            glow: None,
            inset: INSET,
            bottom: height - FOOTER,
            chrome_overlay,
        };
        let mut cards = Vec::new();
        append_cards(&mut cards, style, card_style, focus, SplitLayers::default());
        cards
    }

    fn cards(extra: (u32, u32), top: i32, focus: Option<&PaneFocus>) -> Vec<Card> {
        cards_with_overlay(extra, top, focus, 0)
    }

    #[test]
    fn edge_cards_absorb_the_partial_cell_so_outer_gaps_match() {
        // Without spare pixels, the card keeps its 6 px padding.
        let exact = cards((0, 0), 15, None);
        assert_eq!(exact[0].bounds, [8., 9., 56., 78.]);
        for extra in [(5, 7), (8, 18), (1, 1)] {
            let card = cards(extra, 15, None)[0];
            let (width, footer_top) = (64 + extra.0, 86 + extra.1);
            // 8 px of backdrop on every side: left/top past the 1 px content top, right/bottom.
            assert_eq!(
                card.bounds,
                [8., 9., (width - 8) as f32, (footer_top - 8) as f32]
            );
            assert_eq!(card.content, [14., 15., 50., 72.], "whole cells only");
        }
    }

    #[test]
    fn only_panes_on_the_far_edges_extend_in_a_split() {
        let rect = |y| [0, y, 4, 1];
        let focus = PaneFocus {
            active: rect(0),
            dividers: Vec::new(),
            backgrounds: [rect(0), rect(2)]
                .map(|rect| PaneBackground {
                    rect,
                    color: Rgb { r: 1, g: 2, b: 3 },
                })
                .to_vec(),
        };
        let [upper, lower] = cards((5, 7), 15, Some(&focus))[..] else {
            panic!("two cards");
        };
        assert_eq!(upper.bounds[3], 34. + 6., "the divider gap is unchanged");
        assert_eq!(lower.bounds[3], 93. - 8.);
        assert_eq!([upper.bounds[2], lower.bounds[2]], [61., 61.]);
        assert_eq!(lower.content[3], 72.);
    }

    #[test]
    fn translated_content_is_clipped_inside_the_same_card_bottom() {
        let card = cards((5, 7), 15 + 26, None)[0];
        assert_eq!(card.bounds, [8., 35., 61., 85.]);
        assert_eq!(card.content, [14., 41., 50., 79.], "rows clip at the inset");
    }

    #[test]
    fn chrome_overlay_moves_card_top_aperture_with_fixed_content_and_radius() {
        let closed = cards_with_overlay((5, 7), 15, None, 0)[0];
        let opened = cards_with_overlay((5, 7), 15, None, 26)[0];
        // At 96 DPI, inset is 14 px and margin is 6 px, leaving an 8 px top gutter.
        assert_eq!(closed.bounds, [8., 9., 61., 85.]);
        assert_eq!(
            opened.bounds,
            [8., 34., 61., 85.],
            "only the top outline advances to overlay bottom (26) + top gutter (8)"
        );
        assert_eq!(
            opened.content, closed.content,
            "underlying logical content bounds and ink coordinates stay fixed"
        );
        assert_eq!(opened.content, [14., 15., 50., 72.]);
        assert_eq!(
            opened.radius, closed.radius,
            "corner radius is preserved even when aperture top passes content top"
        );
        assert_eq!(opened.radius, 10.);
        assert_eq!(opened.quad[0], closed.quad[0]);
        assert_eq!(opened.quad[2], closed.quad[2]);
        assert_eq!(opened.quad[3], closed.quad[3]);
        assert!(
            opened.quad[1] < closed.quad[1],
            "NDC top moves down with the aperture"
        );

        // In a vertical split, the intersected upper card's top advances while
        // the non-intersected lower card stays untouched; a fully covered card is omitted.
        let rect = |y| [0, y, 4, 1];
        let focus = PaneFocus {
            active: rect(0),
            dividers: Vec::new(),
            backgrounds: [rect(0), rect(2)]
                .map(|rect| PaneBackground {
                    rect,
                    color: Rgb { r: 1, g: 2, b: 3 },
                })
                .to_vec(),
        };
        let [closed_upper, closed_lower] = cards_with_overlay((5, 7), 15, Some(&focus), 0)[..]
        else {
            panic!("two cards");
        };
        let [opened_upper, opened_lower] = cards_with_overlay((5, 7), 15, Some(&focus), 26)[..]
        else {
            panic!("two cards");
        };
        assert_eq!(opened_upper.bounds, [8., 34., 61., closed_upper.bounds[3]]);
        assert_eq!(opened_upper.content, closed_upper.content);
        assert_eq!(
            opened_upper.radius, 3.,
            "clamped to half_side of 6 px sliver"
        );
        assert_eq!(opened_lower.bounds, closed_lower.bounds);
        assert_eq!(opened_lower.content, closed_lower.content);
        assert_eq!(opened_lower.radius, closed_lower.radius);

        let covered = cards_with_overlay((5, 7), 15, Some(&focus), 32);
        assert_eq!(covered.len(), 1, "completely covered upper card is skipped");
        assert_eq!(covered[0].bounds, closed_lower.bounds);
    }
}
