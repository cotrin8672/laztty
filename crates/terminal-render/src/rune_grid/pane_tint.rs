//! Apply pane colors after Rune has chosen the glyph coverage and atlas entries.
use super::{GridCursors, RuneFont, Scene, rows};
use laztty_display::{Cell, Rgb};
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

#[cfg(test)]
mod tests {
    use super::PaneTint;
    use crate::{
        PaneFocus,
        rune_font::RuneFont,
        rune_grid::{GridCursors, GridPane, RuneGrid},
        test_support::{cell_with_colors, warp_device},
    };
    use bytemuck::Zeroable;
    use laztty_display::Rgb;
    use rune::render::{Instance, Kind};

    #[expect(
        clippy::cast_sign_loss,
        reason = "instance page indices and color atlas rects are non-negative"
    )]
    fn atlas_pixels(grid: &RuneGrid, page: f32, uv: [f32; 4]) -> Vec<u8> {
        let page = &grid.runtime.images.pages[page as usize];
        let [x, y, w, h] = uv.map(|v| v as u32);
        let stride = page.width as usize * 4;
        let data = page.data();
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for row in y..y + h {
            let start = row as usize * stride + x as usize * 4;
            pixels.extend_from_slice(&data[start..start + (w * 4) as usize]);
        }
        pixels
    }

    #[test]
    #[expect(
        clippy::cast_sign_loss,
        reason = "pane colors are rounded to the non-negative byte range"
    )]
    fn inactive_pane_tints_color_glyph_and_keeps_its_alpha_mask() {
        let (device, queue) = warp_device();
        let mut grid = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
        let font = RuneFont::new(96, Some("Consolas"), 11., false).unwrap();
        font.configure(&mut grid.runtime);
        let (cw, ch) = font.cell_size();
        grid.runtime.state.cols = 1;
        grid.runtime.state.cell = font.cell_size();
        let cells = vec![cell_with_colors(
            "🙂",
            Rgb {
                r: 255,
                g: 255,
                b: 255,
            },
            Rgb {
                r: 24,
                g: 24,
                b: 24,
            },
        )];

        let mut quads = Vec::new();
        grid.runtime.text.glyphs(
            &cells[0].text,
            font.style(cells[0].bold, cells[0].italic),
            1.,
            [0.; 2],
            &mut quads,
        );
        let source = quads
            .iter()
            .find_map(|quad| grid.runtime.text.color_glyph_opt(quad.color))
            .expect("🙂 must resolve to a color glyph")
            .clone();
        let (source_width, source_height, source_pixels) =
            source.to_rgba().expect("color glyph RGBA");
        assert!(
            source_pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] != 0 && (pixel[0] != pixel[1] || pixel[1] != pixel[2])),
            "the test glyph must carry color ink"
        );

        // Place and draw the glyph at its native size, avoiding mip downsampling,
        // while keeping its center in the inactive cell.
        let rect = [
            (cw as f32 - source_width as f32) * 0.5,
            (ch as f32 - source_height as f32) * 0.5,
            source_width as f32,
            source_height as f32,
        ];
        let placed = grid
            .runtime
            .images
            .place(&source, [rect[2], rect[3]])
            .expect("place the color glyph in the image atlas");
        let placed_rect = placed.rect.map(|v| v as f32);
        assert_eq!(
            [placed_rect[2], placed_rect[3]],
            [rect[2], rect[3]],
            "the atlas entry must keep the glyph's native size without downsampling"
        );
        let original = Instance {
            rect,
            fill: [0., 0., 0., 1.],
            params: [
                placed.page as f32,
                Kind::Image.as_f32(),
                f32::from(placed.premultiplied),
                1.,
            ],
            uv: placed.rect.map(|v| v as f32),
            clip: rect,
            ..Instance::zeroed()
        };
        let mut instances = [original];
        let focus = PaneFocus {
            active: [1, 0, 1, 1],
            dividers: Vec::new(),
            backgrounds: Vec::new(),
        };
        let mut tint = PaneTint::default();
        tint.apply(
            &mut instances,
            &mut grid.runtime,
            &font,
            &cells,
            GridCursors {
                pane: Some(GridPane { focus: &focus }),
                ..Default::default()
            },
        );

        let tinted = &instances[0];
        assert_eq!(tinted.rect, original.rect);
        assert_eq!(tinted.clip, original.clip);
        assert_eq!(tinted.params[1], Kind::Image.as_f32());
        assert_ne!(
            (tinted.params[0], tinted.uv),
            (original.params[0], original.uv),
            "inactive pane must swap in a dimmed color atlas entry"
        );
        let original_atlas = atlas_pixels(&grid, original.params[0], original.uv);
        let tinted_atlas = atlas_pixels(&grid, tinted.params[0], tinted.uv);
        assert_eq!(original_atlas, source_pixels);

        let mut expected = source_pixels.clone();
        for pixel in expected.as_chunks_mut::<4>().0 {
            let rgb = Rgb {
                r: pixel[0],
                g: pixel[1],
                b: pixel[2],
            };
            let dim = crate::background::pane_rgb(rgb, false)
                .map(|channel| (channel * 255.).round() as u8);
            pixel[..3].copy_from_slice(&dim);
        }
        assert_eq!(tinted_atlas, expected);
        for (source, tinted) in source_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(tinted_atlas.as_chunks::<4>().0)
        {
            assert_eq!(
                tinted[3], source[3],
                "tint must preserve the color glyph's coverage"
            );
        }
        assert_ne!(
            tinted_atlas, source_pixels,
            "inactive pane must dim the ink"
        );
    }
}
