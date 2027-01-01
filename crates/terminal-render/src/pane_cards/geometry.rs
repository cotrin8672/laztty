use super::{Card, CardStyle};
use crate::{
    PaneFocus, SplitLayers,
    background::{BackgroundStyle, pane_rgb},
};
use laztty_display::Rgb;
use laztty_geometry::{
    EdgeRect, ExtentRect, corner_safe_radius, facing_padding, separated_padding,
};

struct Pane {
    bounds: EdgeRect,
    color: Rgb,
    active: bool,
    opacity: f32,
}

// Reuse the layout workspace across frames of a split animation.
// No geometry survives as input to the next frame.
#[derive(Default)]
pub(super) struct Scratch {
    steady: Vec<Pane>,
    moving: Vec<Pane>,
    pane_bounds: Vec<EdgeRect>,
    steady_bounds: Vec<EdgeRect>,
    padding: Vec<[u32; 4]>,
}

impl Scratch {
    pub(super) fn append_cards(
        &mut self,
        cards: &mut Vec<Card>,
        style: BackgroundStyle,
        card_style: CardStyle,
        focus: Option<&PaneFocus>,
        split: SplitLayers<'_>,
    ) {
        let (width, height) = style.placement.viewport;
        let limit = [width, height];
        let content_limit = limit.map(|v| v.saturating_sub(card_style.inset));
        let clipped_edges = |clip: ExtentRect| {
            let mut edges = clip.to_edges();
            edges.right = edges.right.min(content_limit[0]);
            edges.bottom = edges.bottom.min(content_limit[1]);
            edges
        };
        let pane = |clip, color, active, opacity| {
            let bounds = clipped_edges(clip);
            (bounds.left < bounds.right && bounds.top < bounds.bottom).then_some(Pane {
                bounds,
                color,
                active,
                opacity,
            })
        };
        let Self {
            steady,
            moving,
            pane_bounds,
            steady_bounds,
            padding,
        } = self;
        steady.clear();
        moving.clear();
        pane_bounds.clear();
        steady_bounds.clear();
        padding.clear();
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
        moving.extend(split.backgrounds.iter().filter_map(|background| {
            let opacity = split
                .fading
                .filter(|fade| fade.clip == background.clip)
                .map_or(1., |fade| fade.opacity);
            pane(
                ExtentRect::from_xywh(background.clip),
                background.color,
                background.active,
                opacity,
            )
        }));
        let panes = if split.backgrounds.is_empty() {
            steady.as_slice()
        } else {
            moving.as_slice()
        };

        let margin = CardStyle::margin(card_style.dpi);
        // Keep interior gaps tight (2 DIP) so split pane cards sit cohesively together
        // while still revealing a thin Acrylic seam between them.
        let gutter = CardStyle::pixels(2, card_style.dpi);
        let separator = [style.cell_size.0, style.cell_size.1];
        pane_bounds.extend(panes.iter().map(|pane| pane.bounds));
        steady_bounds.extend(steady.iter().map(|pane| pane.bounds));
        padding.extend(pane_bounds.iter().map(|&bounds| {
            // Unchanged panes retain the steady layout's padding while other cards move.
            let neighbors = if steady_bounds.contains(&bounds) {
                steady_bounds.as_slice()
            } else {
                pane_bounds.as_slice()
            };
            facing_padding(bounds, neighbors, margin, gutter, separator)
        }));
        // The grid holds whole cells, so up to a cell less one pixel remains past its
        // last row and column. Cards on those edges absorb it, leaving the same
        // backdrop gap at every outer edge.
        let grid_end = style
            .placement
            .clip_grid(style.grid_size, style.cell_size)
            .map(clipped_edges)
            .map(|edges| [edges.right, edges.bottom]);
        let outer_end = limit.map(|v| v.saturating_sub(card_style.top_gutter()));
        let radius = CardStyle::pixels(10, card_style.dpi) as f32;
        // Composite a balanced darker glass tint over each pane card so cards stand
        // out cleanly from the outer Acrylic bezel while keeping Acrylic open and airy.
        const TINT_OPACITY: f32 = 0.14;
        const TINT_SHADE: f32 = 0.72;
        const INACTIVE_OUTLINE: [f32; 3] = [0.84, 0.88, 0.96];
        let alpha = TINT_OPACITY + (1. - TINT_OPACITY) * style.opacity;
        let color_weight = TINT_OPACITY * TINT_SHADE + (1. - TINT_OPACITY) * style.opacity;
        let base = style.clear_color();
        let base = [base.r, base.g, base.b, base.a].map(|v| v as f32);
        let dpi_scale = card_style.dpi as f32 / 96.;
        for (index, pane) in panes.iter().enumerate() {
            let pad = separated_padding(index, pane_bounds, padding);
            let bounds = pane.bounds.as_array();
            let [x, y, right, bottom] = bounds;
            let mut outer = [
                x.saturating_sub(pad[0]),
                y.saturating_sub(pad[1]),
                right.saturating_add(pad[2]).min(limit[0]),
                bottom.saturating_add(pad[3]).min(limit[1]),
            ];
            if let Some(end) = grid_end {
                for axis in 0..2 {
                    if bounds[axis + 2] >= end[axis] {
                        outer[axis + 2] = outer[axis + 2].max(outer_end[axis]);
                    }
                }
            }
            let content = bounds.map(|v| v as f32);
            let original_bounds = outer.map(|v| v as f32);
            // Keep the logical pane's corners inside the rounded shape even as the gap opens.
            // Derive corner_safe from the original outer bounds so advancing the top aperture
            // past content[1] does not produce a negative y_pad or collapse the card radius.
            let corner_safe = corner_safe_radius(original_bounds, content);
            outer[1] = outer[1].max(card_style.chrome_overlay);
            if outer[1] >= outer[3] {
                continue;
            }
            let bounds = outer.map(|v| v as f32);
            let half_side = 0.5 * (bounds[2] - bounds[0]).min(bounds[3] - bounds[1]);
            let [r, g, b] = pane_rgb(pane.color, pane.active).map(|v| v * color_weight);
            // Positive `w` selects the brighter active focus border; negative `w`
            // renders a subtle neutral 1px glass outline on inactive/unfocused cards.
            let neutral = [
                INACTIVE_OUTLINE[0],
                INACTIVE_OUTLINE[1],
                INACTIVE_OUTLINE[2],
                -dpi_scale,
            ];
            let glow = card_style
                .glow
                .filter(|_| pane.active)
                .map_or(neutral, |c| {
                    [
                        f32::from(c.r) / 255.,
                        f32::from(c.g) / 255.,
                        f32::from(c.b) / 255.,
                        dpi_scale,
                    ]
                });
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
                glow,
                radius: radius.min(half_side).min(corner_safe),
                opacity: pane.opacity,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GridPlacement, PaneBackground};
    use laztty_display::Rgb;

    const CELL: (u32, u32) = (9, 19);
    const INSET: u32 = 14;

    /// Four columns and three rows at 96 DPI, with spare pixels past the grid.
    fn cards_with_overlay(
        extra: (u32, u32),
        top: i32,
        focus: Option<&PaneFocus>,
        chrome_overlay: u32,
    ) -> Vec<Card> {
        let width = 2 * INSET + 4 * CELL.0 + extra.0;
        let height = 1 + 2 * INSET + 3 * CELL.1 + extra.1;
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
            glow: Some(Rgb {
                r: 210,
                g: 224,
                b: 255,
            }),
            inset: INSET,
            chrome_overlay,
        };
        let mut cards = Vec::new();
        let mut scratch = Scratch::default();
        scratch.append_cards(&mut cards, style, card_style, focus, SplitLayers::default());
        let mut repeated = Vec::new();
        scratch.append_cards(
            &mut repeated,
            style,
            card_style,
            focus,
            SplitLayers::default(),
        );
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&cards),
            bytemuck::cast_slice::<_, u8>(&repeated)
        );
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
            let (width, height) = (64 + extra.0, 86 + extra.1);
            // 8 px of backdrop on every side: left/top past the 1 px content top, right/bottom.
            assert_eq!(
                card.bounds,
                [8., 9., (width - 8) as f32, (height - 8) as f32]
            );
            assert_eq!(card.content, [14., 15., 50., 72.], "whole cells only");
        }
    }

    #[test]
    fn split_panes_keep_tight_two_dip_gutters_and_distinct_outlines() {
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
        let result = cards((5, 7), 15, Some(&focus));
        assert_eq!(result.len(), 2, "each split pane renders its own card");
        assert_eq!(
            result[1].bounds[1] - result[0].bounds[3],
            2.,
            "tight 2 DIP interior gutter between split cards"
        );
        assert!(result[0].glow[3] > 0., "active card gets focus outline");
        assert!(
            result[1].glow[3] < 0.,
            "inactive card still gets subtle neutral glass outline"
        );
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
        assert_eq!(closed.bounds, [8., 9., 61., 85.]);
        assert_eq!(
            opened.bounds,
            [8., 26., 61., 85.],
            "the top outline meets the button band without an extra gutter"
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

        let covered = cards_with_overlay((5, 7), 15, None, 85);
        assert!(covered.is_empty(), "completely covered card is skipped");
    }
}
