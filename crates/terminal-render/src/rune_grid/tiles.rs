//! Emit fitted glyphs through Rune's glyph and image atlases at fixed cell positions.
use super::{GridCursors, Scene, pane_tint::PaneTint, rows};
use crate::rune_font::{CellFit, CellRaster};
use bytemuck::Zeroable;
use rune::{
    Color, ColorGamut, Runtime,
    render::{Instance, Kind},
    text::{GlyphEffect, GlyphQuad, RichLayoutOptions, TextSystem, outline::Emit},
};

pub(super) struct Tile {
    pub(super) col: u16,
    pub(super) columns: u16,
    pub(super) text: String,
    pub(super) fit: CellFit,
    pub(super) color: Color,
}

pub(super) fn append(
    output: &mut Vec<Instance>,
    scene: &Scene,
    runtime: &mut Runtime<Scene>,
    quads: &mut Vec<GlyphQuad>,
    cursors: GridCursors<'_>,
    tint: &mut PaneTint,
) {
    let (cw, ch) = (scene.cell.0 as f32, scene.cell.1 as f32);
    runtime.text.set_emit(Emit::Atlas);
    for (row, (narrow, pinned)) in scene.narrow.iter().zip(&scene.pinned).enumerate() {
        for tile in narrow.tiles.iter().chain(&pinned.tiles) {
            let x = f32::from(tile.col) * cw;
            let y = row as f32 * ch;
            let clip = [x, y, x + f32::from(tile.columns) * cw, y + ch];
            let [dx, dy] = tile.fit.offset;
            let origin = [x + dx, y + dy];
            let active = rows::active(
                cursors,
                tile.col,
                row as u16,
                row * usize::from(scene.cols) + usize::from(tile.col),
            );

            let layout = runtime.text.layout_rich_with(
                &tile.text,
                &[],
                tile.fit.style,
                1.,
                None,
                RichLayoutOptions::default().byte_order(true),
            );
            runtime.text.set_glyph_inks(tile.color, &[]);
            let original = tile.color.premul_srgb(1.);
            let fill = if active {
                original
            } else {
                tint.dim_fill(original)
            };
            let (scale, impression, exponent) = match tile.fit.raster {
                CellRaster::Glyph { .. } => (None, None, runtime.text.coverage_exponent(original)),
                // Use the outline mask's coverage for fitted hairlines.
                CellRaster::FittedOutline { scale, impression } => (Some(scale), impression, 1.),
            };
            let emit = |text: &mut TextSystem, at: [f32; 2], quads: &mut Vec<GlyphQuad>| {
                quads.clear();
                if let Some(scale) = scale {
                    let rounded = at.map(f32::round);
                    text.set_glide([at[0] - rounded[0], at[1] - rounded[1]]);
                    text.glyphs_for_layout_scaled(&layout, rounded, scale, false, quads);
                    text.set_glide([0.; 2]);
                } else {
                    text.glyphs_for_layout(&layout, 1., at, false, quads);
                }
            };
            if let CellRaster::Glyph { stroke } = tile.fit.raster
                && stroke > 0.
            {
                runtime
                    .text
                    .set_glyph_effect(Some(GlyphEffect::Stroke { width_px: stroke }));
                emit(&mut runtime.text, origin, quads);
                output.extend(
                    quads
                        .iter()
                        .filter(|q| q.color == 0)
                        .map(|q| mask(q, clip, fill, exponent)),
                );
                runtime.text.set_glyph_effect(None);
            }

            emit(&mut runtime.text, origin, quads);
            for q in quads.iter() {
                if q.color == 0 {
                    output.push(mask(q, clip, fill, exponent));
                } else if let Some(source) = runtime.text.color_glyph_opt(q.color).cloned() {
                    let source = if active {
                        source
                    } else {
                        tint.dim_image(&source).cloned().unwrap_or(source)
                    };
                    if let Some(placed) = runtime.images.place(&source, [q.rect[2], q.rect[3]]) {
                        // Rune's image instance flags encode premultiplication and Display P3.
                        let flags = u8::from(placed.premultiplied)
                            | (u8::from(placed.gamut == ColorGamut::DisplayP3) << 3);
                        output.push(Instance {
                            rect: q.rect,
                            clip,
                            fill: [0., 0., 0., fill[3]],
                            params: [
                                placed.page as f32,
                                Kind::Image.as_f32(),
                                f32::from(flags),
                                1.,
                            ],
                            uv: placed.rect.map(|v| v as f32),
                            ..Instance::zeroed()
                        });
                    }
                }
            }
            if let Some([dx, dy]) = impression {
                let fill = fill.map(|channel| channel * 0.94);
                emit(&mut runtime.text, [origin[0] + dx, origin[1] + dy], quads);
                output.extend(
                    quads
                        .iter()
                        .filter(|q| q.color == 0)
                        .map(|q| mask(q, clip, fill, exponent)),
                );
            }
        }
    }
}

pub(super) fn mask(q: &GlyphQuad, clip: [f32; 4], fill: [f32; 4], exponent: f32) -> Instance {
    let [u, v] = q.atlas_uv();
    Instance {
        rect: q.rect,
        clip,
        fill,
        radii: [f32::from(u8::from(q.lcd)), 0., 0., 0.],
        params: [0., Kind::Glyph.as_f32(), q.atlas_page() as f32, exponent],
        uv: [u, v, 0., 0.],
        ..Instance::zeroed()
    }
}
