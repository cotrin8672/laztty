//! Apply pane colors after Rune has chosen the glyph coverage and atlas entries.
use super::{GridCursors, RuneFont, Scene, rows};
use laztty_core::{Cell, Rgb};
use rune::{
    Pixels, Runtime,
    render::{Instance, Kind},
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct PaneTint {
    // Different faces, sizes and styles may choose different colour glyphs for the same cluster.
    // Font changes drop the cache at the same time as the retained grid rows.
    images: HashMap<(String, bool, bool), Vec<(Pixels, Pixels)>>,
    colors: HashMap<Rgb, [f32; 3]>,
    fitted_images: HashMap<(u64, u64), Pixels>,
}

impl PaneTint {
    pub(super) fn apply(
        &mut self,
        instances: &mut [Instance],
        rt: &mut Runtime<Scene>,
        font: &RuneFont,
        cells: &[Cell],
        cursors: GridCursors<'_>,
    ) {
        let (cw, ch) = font.cell_size();
        let cols = rt.state.cols;
        for item in instances {
            let [x, y, w, h] = item.rect;
            let col = ((x + w * 0.5) / cw as f32).floor() as i32;
            let row = ((y + h * 0.5) / ch as f32).floor() as i32;
            if col < 0 || col >= i32::from(cols) || row < 0 {
                continue;
            }
            let (Ok(mut col), Ok(row)) = (u16::try_from(col), u16::try_from(row)) else {
                continue;
            };
            let start = usize::from(row) * usize::from(cols);
            let Some(cell) = cells.get(start + usize::from(col)) else {
                continue;
            };
            if cell.wide_spacer {
                col = col.saturating_sub(1);
            }
            let index = start + usize::from(col);
            if rows::active(cursors, col, row, index) {
                continue;
            }
            if item.params[1] != Kind::Image.as_f32() {
                // Changing only the output RGB leaves Rune's mask and the
                // coverage exponent calculated from the original ink intact.
                item.fill = self.dim_fill(item.fill);
                continue;
            }
            let cell = &cells[index];
            let key = (cell.text.to_string(), cell.bold, cell.italic);
            if self.images.len() >= 256 && !self.images.contains_key(&key) {
                self.images.clear();
            }
            let sources = self.images.entry(key).or_insert_with(|| {
                let mut quads = Vec::new();
                rt.text.glyphs(
                    &cell.text,
                    font.style(cell.bold, cell.italic),
                    1.,
                    [0., 0.],
                    &mut quads,
                );
                quads
                    .iter()
                    .filter_map(|quad| {
                        let source = rt.text.color_glyph_opt(quad.color)?.clone();
                        let tinted = dim_pixels(&source)?;
                        Some((source, tinted))
                    })
                    .collect()
            });
            for (source, tinted) in sources.iter() {
                let Some(original) = rt.images.place(source, [w, h]) else {
                    continue;
                };
                if original.page as f32 != item.params[0]
                    || original.rect.map(|v| v as f32) != item.uv
                {
                    continue;
                }
                if let Some(placed) = rt.images.place(tinted, [w, h]) {
                    item.params[0] = placed.page as f32;
                    // from_rgba supplies ordinary, straight sRGB; Rune can premultiply a sampled mip.
                    item.params[2] = u32::from(placed.premultiplied) as f32;
                    item.uv = placed.rect.map(|v| v as f32);
                }
                break;
            }
        }
    }

    pub(super) fn dim_fill(&mut self, fill: [f32; 4]) -> [f32; 4] {
        let [r, g, b, a] = fill;
        if a <= 0. {
            return fill;
        }
        #[expect(
            clippy::cast_sign_loss,
            reason = "premultiplied fill components are non-negative"
        )]
        let byte = |v: f32| (v * 255. / a).round() as u8;
        let rgb = Rgb {
            r: byte(r),
            g: byte(g),
            b: byte(b),
        };
        if self.colors.len() >= 256 && !self.colors.contains_key(&rgb) {
            self.colors.clear();
        }
        let dim = self
            .colors
            .entry(rgb)
            .or_insert_with(|| crate::background::pane_rgb(rgb, false));
        [dim[0] * a, dim[1] * a, dim[2] * a, a]
    }

    pub(super) fn dim_image(&mut self, source: &Pixels) -> Option<&Pixels> {
        let key = source.signature();
        if self.fitted_images.len() >= 256 && !self.fitted_images.contains_key(&key) {
            self.fitted_images.clear();
        }
        match self.fitted_images.entry(key) {
            std::collections::hash_map::Entry::Occupied(cached) => Some(cached.into_mut()),
            std::collections::hash_map::Entry::Vacant(slot) => {
                Some(slot.insert(dim_pixels(source)?))
            }
        }
    }
}

fn dim_pixels(source: &Pixels) -> Option<Pixels> {
    let (width, height, mut rgba) = source.to_rgba()?;
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let rgb = Rgb {
            r: pixel[0],
            g: pixel[1],
            b: pixel[2],
        };
        #[expect(
            clippy::cast_sign_loss,
            reason = "pane colors are clamped to the non-negative byte range"
        )]
        let dim = crate::background::pane_rgb(rgb, false).map(|v| (v * 255.).round() as u8);
        pixel[..3].copy_from_slice(&dim);
    }
    Some(Pixels::from_rgba(width, height, rgba))
}
