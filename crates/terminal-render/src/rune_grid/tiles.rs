//! Emit fitted glyphs through Rune's glyph and image atlases at fixed cell positions.
use super::{GridCursors, Scene, pane_tint::PaneTint, rows};
use crate::rune_font::{CellFit, CellRaster, RuneFont};
use bytemuck::Zeroable;
use laztty_core::Cell;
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
    let pitch = scene.row_pitch() as f32;
    runtime.text.set_emit(Emit::Atlas);
    for (row, (narrow, pinned)) in scene.narrow.iter().zip(&scene.pinned).enumerate() {
        for tile in narrow.tiles.iter().chain(&pinned.tiles) {
            let x = f32::from(tile.col) * cw;
            let y = row as f32 * pitch;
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
            let (scale, impression) = match tile.fit.raster {
                CellRaster::Glyph { .. } => (None, None),
                CellRaster::FittedOutline { scale, impression } => (Some(scale), impression),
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
                        .map(|q| mask(q, clip, fill)),
                );
                runtime.text.set_glyph_effect(None);
            }

            emit(&mut runtime.text, origin, quads);
            append_quads(output, runtime, quads, clip, fill, active, tint);
            if let Some([dx, dy]) = impression {
                let fill = fill.map(|channel| channel * 0.94);
                emit(&mut runtime.text, [origin[0] + dx, origin[1] + dy], quads);
                output.extend(
                    quads
                        .iter()
                        .filter(|q| q.color == 0)
                        .map(|q| mask(q, clip, fill)),
                );
            }
        }
    }
}

pub(super) fn append_sized(
    output: &mut Vec<Instance>,
    runtime: &mut Runtime<Scene>,
    font: &RuneFont,
    cells: &[Cell],
    quads: &mut Vec<GlyphQuad>,
    cursors: GridCursors<'_>,
    tint: &mut PaneTint,
) {
    let scene = &runtime.state;
    let cols = usize::from(scene.cols);
    let [cw, ch] = [scene.cell.0 as f32, scene.cell.1 as f32];
    runtime.text.set_emit(Emit::Atlas);
    for block in cursors.sized_text {
        let [ox, oy] = block.origin;
        let [width, height] = block.size;
        let [n, d] = block.fraction;
        let fraction = if d == 0 {
            1.0
        } else {
            f32::from(n) / f32::from(d)
        };
        let scale = f32::from(height) * fraction;
        let align = |space: f32, mode: u8| match mode {
            1 => space.max(0.0),
            2 => space.max(0.0) * 0.5,
            _ => 0.0,
        };
        for clip in &block.clips {
            let x = ox + i32::from(clip.offset[0]);
            let y = oy + i32::from(clip.offset[1]);
            let [w, h] = clip.size;
            for row in y..y + i32::from(h) {
                let Ok(row_index) = usize::try_from(row) else {
                    continue;
                };
                let mut col = x;
                let end = x + i32::from(w);
                while col < end {
                    let index = row_index * cols + col as usize;
                    let Some(cell) = cells.get(index) else { break };
                    let start = col;
                    col += 1;
                    while col < end && cells.get(row_index * cols + col as usize) == Some(cell) {
                        col += 1;
                    }
                    let mut style = font.cell_style(
                        &block.text,
                        cell.bold,
                        cell.italic,
                        u16::from(block.size[0]),
                    );
                    style.size *= scale;
                    style = style.lh(ch * scale);
                    let layout = runtime.text.layout_rich_with(
                        &block.text,
                        &[],
                        style,
                        1.0,
                        None,
                        RichLayoutOptions::default().byte_order(true),
                    );
                    let origin = [
                        ox as f32 * cw
                            + align(f32::from(width) * cw - layout.full_width(), block.align[0]),
                        oy as f32 * ch + align(ch * (f32::from(height) - scale), block.align[1]),
                    ];
                    let clip = [
                        start as f32 * cw,
                        row as f32 * ch,
                        col as f32 * cw,
                        (row + 1) as f32 * ch,
                    ];
                    let active = rows::active(cursors, start as u16, row as u16, index);
                    let original = rows::color(cell.fg, true).premul_srgb(1.0);
                    let fill = if active {
                        original
                    } else {
                        tint.dim_fill(original)
                    };
                    runtime.text.set_glyph_inks(rows::color(cell.fg, true), &[]);
                    let synthetic = cell.bold && font.synthetic_bold();
                    if synthetic {
                        runtime.text.set_glyph_effect(Some(GlyphEffect::Stroke {
                            width_px: style.size / 48.0,
                        }));
                        quads.clear();
                        runtime
                            .text
                            .glyphs_for_layout(&layout, 1.0, origin, false, quads);
                        output.extend(
                            quads
                                .iter()
                                .filter(|q| q.color == 0)
                                .map(|q| mask(q, clip, fill)),
                        );
                        runtime.text.set_glyph_effect(None);
                    }
                    quads.clear();
                    runtime
                        .text
                        .glyphs_for_layout(&layout, 1.0, origin, false, quads);
                    append_quads(output, runtime, quads, clip, fill, active, tint);
                }
            }
        }
    }
}

fn append_quads(
    output: &mut Vec<Instance>,
    runtime: &mut Runtime<Scene>,
    quads: &[GlyphQuad],
    clip: [f32; 4],
    fill: [f32; 4],
    active: bool,
    tint: &mut PaneTint,
) {
    for q in quads.iter() {
        if q.color == 0 {
            output.push(mask(q, clip, fill));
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
}

pub(super) fn mask(q: &GlyphQuad, clip: [f32; 4], fill: [f32; 4]) -> Instance {
    let [u, v] = q.atlas_uv();
    Instance {
        rect: q.rect,
        clip,
        fill,
        radii: [f32::from(u8::from(q.lcd)), 0., 0., 0.],
        params: [0., Kind::Glyph.as_f32(), q.atlas_page() as f32, 1.],
        uv: [u, v, 0., 0.],
        ..Instance::zeroed()
    }
}
