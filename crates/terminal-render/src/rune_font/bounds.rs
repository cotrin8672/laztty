//! Device-pixel coverage for outlines measured near a terminal cell edge.
use rune::{
    Color, TextStyle,
    text::{ATLAS_SIZE, GlyphEffect, GlyphQuad, RichLayoutOptions, TextSystem},
};

pub(super) struct RasterBounds {
    text: TextSystem,
    quads: Vec<GlyphQuad>,
}

type Extents = ([f32; 4], [f32; 4]);

impl RasterBounds {
    pub(super) fn new(text: TextSystem) -> Self {
        Self {
            text,
            quads: Vec::new(),
        }
    }

    pub(super) fn begin_frame(&mut self) {
        self.text.begin_frame();
    }

    pub(super) fn measure(&mut self, text: &str, style: TextStyle, stroke: f32) -> Option<Extents> {
        let layout = self.text.layout_rich_with(
            text,
            &[],
            style,
            1.,
            None,
            RichLayoutOptions::default().byte_order(true),
        );
        self.text.set_glyph_inks(Color::WHITE, &[]);
        self.quads.clear();
        self.text
            .glyphs_for_layout(&layout, 1., [0., 0.], false, &mut self.quads);
        let fill = self.bounds()?;
        let mut stroked = fill;
        if stroke > 0. {
            self.text
                .set_glyph_effect(Some(GlyphEffect::Stroke { width_px: stroke }));
            self.quads.clear();
            self.text
                .glyphs_for_layout(&layout, 1., [0., 0.], false, &mut self.quads);
            self.text.set_glyph_effect(None);
            if let Some(bounds) = self.bounds() {
                stroked = union(stroked, bounds);
            }
        }
        Some((fill, stroked))
    }

    fn bounds(&self) -> Option<[f32; 4]> {
        self.quads
            .iter()
            .filter_map(|quad| self.bounds_of(quad))
            .reduce(union)
    }

    fn bounds_of(&self, quad: &GlyphQuad) -> Option<[f32; 4]> {
        let [x, y, width, height] = quad.rect;
        let (bounds, scale) = if let Some(image) = self.text.color_glyph_opt(quad.color) {
            image.with_rgba(|w, h, pixels| {
                let bounds = occupied(w as usize, h as usize, |col, row| {
                    pixels[(row * w as usize + col) * 4 + 3] != 0
                })?;
                Some((bounds, [width / w as f32, height / h as f32]))
            })??
        } else {
            let page = self.text.atlas.page_data(quad.atlas_page())?;
            #[expect(
                clippy::cast_sign_loss,
                reason = "atlas UVs and glyph rect sizes are non-negative"
            )]
            let [u, v] = quad.atlas_uv().map(|v| v as usize);
            let stride = usize::from(quad.lcd) * 2 + 1;
            #[expect(
                clippy::cast_sign_loss,
                reason = "glyph quad rect dimensions are non-negative"
            )]
            let (pixel_width, pixel_height) = (width as usize, height as usize);
            let bounds = occupied(pixel_width, pixel_height, |col, row| {
                let start = (v + row) * ATLAS_SIZE as usize + u + col * stride;
                page.get(start..start + stride)
                    .is_some_and(|samples| samples.iter().any(|&a| a != 0))
            })?;
            (bounds, [1.; 2])
        };
        let [left, top, right, bottom] = bounds.map(|v| v as f32);
        Some([
            x + scale[0] * left,
            y + scale[1] * top,
            x + scale[0] * right,
            y + scale[1] * bottom,
        ])
    }
}

fn occupied(
    width: usize,
    height: usize,
    alpha: impl Fn(usize, usize) -> bool,
) -> Option<[usize; 4]> {
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for row in 0..height {
        for col in 0..width {
            if alpha(col, row) {
                left = left.min(col);
                top = top.min(row);
                right = right.max(col + 1);
                bottom = bottom.max(row + 1);
            }
        }
    }
    (right > left && bottom > top).then_some([left, top, right, bottom])
}

fn union([l, t, r, b]: [f32; 4], [x, y, w, h]: [f32; 4]) -> [f32; 4] {
    [l.min(x), t.min(y), r.max(w), b.max(h)]
}
