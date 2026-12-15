//! Emit fitted glyphs through Rune's glyph and image atlases at fixed cell positions.
use super::{GridCursors, Scene, pane_tint::PaneTint, rows};
use crate::rune_font::{CellFit, CellRaster, RuneFont};
use bytemuck::Zeroable;
use laztty_core::{Cell, SizedText};
use rune::{
    Color, ColorGamut, Runtime,
    render::{Instance, Kind},
    text::{GlyphEffect, GlyphQuad, RichLayoutOptions, TextSystem, outline::Emit},
};

use std::{
    cell::RefCell,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

#[cfg(test)]
thread_local! {
    static TILE_CACHE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_tile_cache_hits_for_test() -> usize {
    TILE_CACHE_HITS.with(|hits| hits.replace(0))
}

pub(super) struct Tile {
    pub(super) col: u16,
    pub(super) columns: u16,
    pub(super) text: String,
    pub(super) fit: CellFit,
    pub(super) color: Color,
}

pub(super) struct DrawnTiles {
    emit_key: u64,
    cell: (u32, u32),
    pitch: f32,
    active_key: u64,
    row_y: f32,
    instances: Vec<Instance>,
    pages: Vec<(u16, u32)>,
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
    runtime.text.set_glyph_effect(None);
    runtime.text.set_glide([0.; 2]);
    runtime.text.set_glyph_inks(Color::TRANSPARENT, &[]);
    for (row, (narrow, pinned)) in scene.narrow.iter().zip(&scene.pinned).enumerate() {
        for (tiles, drawn) in [
            (&narrow.tiles, &narrow.drawn),
            (&pinned.tiles, &pinned.drawn),
        ] {
            if !tiles.is_empty() {
                emit_row_tiles(
                    output,
                    scene,
                    runtime,
                    quads,
                    cursors,
                    tint,
                    (cw, ch),
                    pitch,
                    row,
                    tiles,
                    drawn,
                );
            }
        }
    }
}

/// Returns the exact vertical shift `dy = new_y - old_y` when shifting cached instances matches
/// fresh emission bit-for-bit (integer shift, matching subpixel phase, no zero-crossing or round drift).
fn drawn_dy(tiles: &[Tile], old_y: f32, new_y: f32) -> Option<f32> {
    if new_y.to_bits() == old_y.to_bits() {
        return Some(0.);
    }
    let dy = new_y - old_y;
    if !dy.is_finite()
        || dy == 0.
        || dy != dy.trunc()
        || old_y + dy != new_y
        || (old_y * 256.).fract() != 0.
        || (new_y * 256.).fract() != 0.
    {
        return None;
    }
    for tile in tiles {
        let off = tile.fit.offset[1];
        let old_at = old_y + off;
        let new_at = new_y + off;
        if old_at + dy != new_at
            || old_at.is_sign_negative() != new_at.is_sign_negative()
            || (new_at - new_at.floor()).to_bits() != (old_at - old_at.floor()).to_bits()
        {
            return None;
        }
        if let CellRaster::FittedOutline { impression, .. } = tile.fit.raster {
            let shift_round_matches = |offset_y: f32| {
                let old_at = old_y + offset_y;
                let new_at = new_y + offset_y;
                let old_rounded = old_at.round();
                let new_rounded = new_at.round();
                old_rounded + dy == new_rounded
                    && (new_at - new_rounded).to_bits() == (old_at - old_rounded).to_bits()
            };
            if !shift_round_matches(off) {
                return None;
            }
            if let Some([_, imp_dy]) = impression
                && !shift_round_matches(off + imp_dy)
            {
                return None;
            }
        }
    }
    Some(dy)
}

#[allow(clippy::too_many_arguments)]
fn emit_row_tiles(
    output: &mut Vec<Instance>,
    scene: &Scene,
    runtime: &mut Runtime<Scene>,
    quads: &mut Vec<GlyphQuad>,
    cursors: GridCursors<'_>,
    tint: &mut PaneTint,
    (cw, ch): (f32, f32),
    pitch: f32,
    row: usize,
    tiles: &[Tile],
    drawn: &RefCell<Option<DrawnTiles>>,
) {
    let row_y = row as f32 * pitch;
    // Query inside the loop so any atlas allocation/eviction by earlier rows in this frame is observed.
    let emit_key = runtime.text.emit_key();
    let mut hasher = DefaultHasher::new();
    cursors.pane.is_some().hash(&mut hasher);
    tiles.len().hash(&mut hasher);
    for tile in tiles {
        rows::active(
            cursors,
            tile.col,
            row as u16,
            row * usize::from(scene.cols) + usize::from(tile.col),
        )
        .hash(&mut hasher);
    }
    let active_key = hasher.finish();
    let borrowed = drawn.borrow();
    if let Some(cached) = borrowed.as_ref().filter(|cached| {
        cached.emit_key == emit_key
            && cached.cell == scene.cell
            && cached.pitch == pitch
            && cached.active_key == active_key
    }) && let Some(dy) = drawn_dy(tiles, cached.row_y, row_y)
    {
        #[cfg(test)]
        TILE_CACHE_HITS.with(|hits| hits.set(hits.get().saturating_add(1)));
        for &(page, texels) in &cached.pages {
            runtime.text.touch_quad(page, texels);
        }
        if dy == 0. {
            output.extend_from_slice(&cached.instances);
        } else {
            output.extend(cached.instances.iter().map(|item| {
                let mut shifted = *item;
                shifted.rect[1] += dy;
                shifted.clip[1] += dy;
                shifted.clip[3] += dy;
                shifted
            }));
        }
        return;
    }
    drop(borrowed);

    let start = output.len();
    let mut pages = Some(Vec::new());
    for tile in tiles {
        let x = f32::from(tile.col) * cw;
        let y = row_y;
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
            append_masks(output, quads, clip, fill, &mut pages);
            runtime.text.set_glyph_effect(None);
        }

        emit(&mut runtime.text, origin, quads);
        append_quads_cached(output, runtime, quads, clip, fill, active, tint, &mut pages);
        if let Some([dx, dy]) = impression {
            let fill = fill.map(|channel| channel * 0.94);
            emit(&mut runtime.text, [origin[0] + dx, origin[1] + dy], quads);
            append_masks(output, quads, clip, fill, &mut pages);
        }
    }
    if let Some(pages) = pages {
        *drawn.borrow_mut() = Some(DrawnTiles {
            emit_key: runtime.text.emit_key(),
            cell: scene.cell,
            pitch,
            active_key,
            row_y,
            instances: output[start..].to_vec(),
            pages,
        });
    }
}

fn record_mask_page(q: &GlyphQuad, pages: &mut Option<Vec<(u16, u32)>>) {
    if q.outline.is_some() {
        *pages = None;
        return;
    }
    if let Some(pages) = pages.as_mut() {
        let page = q.atlas_page() as u16;
        #[expect(clippy::cast_sign_loss, reason = "atlas texel count is non-negative")]
        let texels = (q.rect[2] * if q.lcd { 3.0 } else { 1.0 } * q.rect[3]) as u32;
        if let Some(entry) = pages.iter_mut().find(|entry| entry.0 == page) {
            entry.1 += texels;
        } else {
            pages.push((page, texels));
        }
    }
}

fn append_masks(
    output: &mut Vec<Instance>,
    quads: &[GlyphQuad],
    clip: [f32; 4],
    fill: [f32; 4],
    pages: &mut Option<Vec<(u16, u32)>>,
) {
    for q in quads.iter().filter(|q| q.color == 0) {
        record_mask_page(q, pages);
        output.push(mask(q, clip, fill));
    }
}

#[allow(clippy::too_many_arguments)]
fn append_quads_cached(
    output: &mut Vec<Instance>,
    runtime: &mut Runtime<Scene>,
    quads: &[GlyphQuad],
    clip: [f32; 4],
    fill: [f32; 4],
    active: bool,
    tint: &mut PaneTint,
    pages: &mut Option<Vec<(u16, u32)>>,
) {
    for q in quads {
        if q.color == 0 {
            record_mask_page(q, pages);
            output.push(mask(q, clip, fill));
        } else {
            *pages = None;
            push_color_glyph(output, runtime, q, clip, fill, active, tint);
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
    runtime.text.set_emit(Emit::Atlas);
    for block in cursors.sized_text {
        let [ox, oy] = block.origin;
        let height = block.size[1];
        let [n, d] = block.fraction;
        let fraction = if d == 0 {
            1.0
        } else {
            f32::from(n) / f32::from(d)
        };
        let scale = f32::from(height) * fraction;
        for clip in &block.clips {
            let x = ox + i32::from(clip.offset[0]);
            let y = oy + i32::from(clip.offset[1]);
            let [w, h] = clip.size;
            for row in y..y + i32::from(h) {
                let Ok(row_index) = usize::try_from(row) else {
                    continue;
                };
                let Ok(row_cell) = u16::try_from(row) else {
                    continue;
                };
                let mut col = x.max(0);
                let end = x + i32::from(w);
                while col < end {
                    let Ok(col_index) = usize::try_from(col) else {
                        break;
                    };
                    let index = row_index * cols + col_index;
                    let Some(cell) = cells.get(index) else { break };
                    let start = col;
                    col += 1;
                    while col < end
                        && usize::try_from(col)
                            .ok()
                            .and_then(|col| cells.get(row_index * cols + col))
                            == Some(cell)
                    {
                        col += 1;
                    }
                    let Ok(start_cell) = u16::try_from(start) else {
                        break;
                    };
                    append_sized_run(
                        output,
                        runtime,
                        font,
                        quads,
                        SizedRun {
                            block,
                            cell,
                            row,
                            start,
                            end: col,
                            start_cell,
                            row_cell,
                            index,
                            scale,
                        },
                        cursors,
                        tint,
                    );
                }
            }
        }
    }
}

fn align_sized(space: f32, mode: u8) -> f32 {
    match mode {
        1 => space.max(0.0),
        2 => space.max(0.0) * 0.5,
        _ => 0.0,
    }
}

struct SizedRun<'a> {
    block: &'a SizedText,
    cell: &'a Cell,
    row: i32,
    start: i32,
    end: i32,
    start_cell: u16,
    row_cell: u16,
    index: usize,
    scale: f32,
}

#[allow(clippy::too_many_arguments)]
fn append_sized_run(
    output: &mut Vec<Instance>,
    runtime: &mut Runtime<Scene>,
    font: &RuneFont,
    quads: &mut Vec<GlyphQuad>,
    run: SizedRun<'_>,
    cursors: GridCursors<'_>,
    tint: &mut PaneTint,
) {
    let SizedRun {
        block,
        cell,
        row,
        start,
        end,
        start_cell,
        row_cell,
        index,
        scale,
    } = run;
    let [cw, ch] = [runtime.state.cell.0 as f32, runtime.state.cell.1 as f32];
    let [ox, oy] = block.origin;
    let [width, height] = block.size;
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
        ox as f32 * cw + align_sized(f32::from(width) * cw - layout.full_width(), block.align[0]),
        oy as f32 * ch + align_sized(ch * (f32::from(height) - scale), block.align[1]),
    ];
    let clip = [
        start as f32 * cw,
        row as f32 * ch,
        end as f32 * cw,
        (row + 1) as f32 * ch,
    ];
    let active = rows::active(cursors, start_cell, row_cell, index);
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
        } else {
            push_color_glyph(output, runtime, q, clip, fill, active, tint);
        }
    }
}

fn push_color_glyph(
    output: &mut Vec<Instance>,
    runtime: &mut Runtime<Scene>,
    q: &GlyphQuad,
    clip: [f32; 4],
    fill: [f32; 4],
    active: bool,
    tint: &mut PaneTint,
) {
    if let Some(source) = runtime.text.color_glyph_opt(q.color).cloned() {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tile(offset_y: f32, raster: CellRaster) -> Tile {
        Tile {
            col: 0,
            columns: 1,
            text: "x".into(),
            fit: CellFit {
                style: rune::TextStyle::new(14., 400.),
                offset: [0., offset_y],
                raster,
            },
            color: Color::WHITE,
        }
    }

    #[test]
    fn drawn_dy_guards_zero_crossing_impression_and_round_drift() {
        let zero_cross = test_tile(
            -0.5,
            CellRaster::FittedOutline {
                scale: 0.75,
                impression: None,
            },
        );
        assert_eq!(drawn_dy(&[zero_cross], 0., 20.), None);

        let imp_cross = test_tile(
            1.25,
            CellRaster::FittedOutline {
                scale: 0.75,
                impression: Some([0.5, -1.75]),
            },
        );
        assert_eq!(drawn_dy(&[imp_cross], 0., 20.), None);

        let safe = test_tile(
            2.25,
            CellRaster::FittedOutline {
                scale: 0.75,
                impression: Some([0.5, -0.5]),
            },
        );
        assert_eq!(drawn_dy(&[safe], 0., 20.), Some(20.));

        let drift = test_tile(
            0.49999997,
            CellRaster::FittedOutline {
                scale: 0.75,
                impression: None,
            },
        );
        assert_eq!(drawn_dy(&[drift], 0., 500.), None);
    }
}
