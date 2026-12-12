use super::{Card, CardStyle};
use crate::{
    PaneFocus, SplitLayers,
    background::{BackgroundStyle, pane_rgb},
};
use laztty_geometry::corner_safe_radius;

pub(super) fn append_cards(
    cards: &mut Vec<Card>,
    style: BackgroundStyle,
    card_style: CardStyle,
    _focus: Option<&PaneFocus>,
    _split: SplitLayers<'_>,
) {
    let (width, height) = style.placement.viewport;
    let limit = [width, height.min(card_style.bottom)];
    let content_limit = limit.map(|v| v.saturating_sub(card_style.inset));
    let Some([x, y, w, h]) = style.placement.clip_grid(style.grid_size, style.cell_size) else {
        return;
    };
    let right = x.saturating_add(w).min(content_limit[0]);
    let bottom = y.saturating_add(h).min(content_limit[1]);
    if x >= right || y >= bottom {
        return;
    }

    let margin = CardStyle::margin(card_style.dpi);
    // The grid holds whole cells, so up to a cell less one pixel remains past its
    // last row and column. The unified card absorbs it, leaving the same
    // backdrop gap at every outer edge instead of a band above the footer.
    let outer_end = limit.map(|v| v.saturating_sub(card_style.top_gutter()));
    let aperture_top = card_style.aperture_top();
    let radius = CardStyle::pixels(10, card_style.dpi) as f32;
    // Composite a whisper-light glass tint over the unified workspace surface so
    // Acrylic stays open and airy while the 1px specular contour defines the card.
    const TINT_OPACITY: f32 = 0.04;
    const TINT_SHADE: f32 = 0.82;
    let alpha = TINT_OPACITY + (1. - TINT_OPACITY) * style.opacity;
    let color_weight = TINT_OPACITY * TINT_SHADE + (1. - TINT_OPACITY) * style.opacity;
    let base = style.clear_color();
    let base = [base.r, base.g, base.b, base.a].map(|v| v as f32);

    let mut outer = [
        x.saturating_sub(margin),
        y.saturating_sub(margin),
        right.saturating_add(margin).max(outer_end[0]).min(limit[0]),
        bottom
            .saturating_add(margin)
            .max(outer_end[1])
            .min(limit[1]),
    ];
    let content = [x, y, right, bottom].map(|v| v as f32);
    let original_bounds = outer.map(|v| v as f32);
    // Keep the logical grid corners inside the rounded shape even as the top aperture moves.
    let corner_safe = corner_safe_radius(original_bounds, content);
    if aperture_top > 0 {
        outer[1] = outer[1].max(aperture_top);
        if outer[1] >= outer[3] {
            return;
        }
    }
    let bounds = outer.map(|v| v as f32);
    let half_side = 0.5 * (bounds[2] - bounds[0]).min(bounds[3] - bounds[1]);
    let [r, g, b] = pane_rgb(style.color, true).map(|v| v * color_weight);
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
        glow: card_style.glow.map_or([0.; 4], |c| {
            [
                f32::from(c.r) / 255.,
                f32::from(c.g) / 255.,
                f32::from(c.b) / 255.,
                card_style.dpi as f32 / 96.,
            ]
        }),
        radius: radius.min(half_side).min(corner_safe),
        opacity: 1.,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GridPlacement, PaneBackground};
    use laztty_core::Rgb;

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
    fn split_panes_share_one_unified_card_across_the_grid() {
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
        assert_eq!(result.len(), 1, "unified single card wraps all split panes");
        assert_eq!(result[0].bounds, [8., 9., 61., 85.]);
        assert_eq!(result[0].content, [14., 15., 50., 72.]);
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

        let covered = cards_with_overlay((5, 7), 15, None, 80);
        assert!(covered.is_empty(), "completely covered card is skipped");
    }
}
