//! Rasterize a fixed grid through Sugarloaf's CPU atlas and count actual pixels.
use bytemuck::Zeroable;
use std::{fs, hint::black_box, path::PathBuf, time::Instant};
use sugarloaf::{
    grid::{CellBg, CellText, GlyphKey, GridUniforms, RasterizedGlyph, cpu::CpuGridRenderer},
    swash::{
        FontRef,
        scale::{Render, ScaleContext, Source},
    },
};

fn main() {
    const COLS: usize = 120;
    const ROWS: usize = 36;
    const CELL_W: usize = 9;
    const CELL_H: usize = 19;
    const WIDTH: usize = COLS * CELL_W;
    const HEIGHT: usize = ROWS * CELL_H;
    let font_dir = PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
    let mono = fs::read(font_dir.join("CascadiaMono.ttf")).unwrap();
    let cjk = fs::read(font_dir.join("YuGothR.ttc")).unwrap();
    let mut grid = CpuGridRenderer::new(COLS as u32, ROWS as u32);
    let mut scale = ScaleContext::new();
    let mut pattern = Vec::new();
    let mut advance = 0;
    for ch in "A/\\─日".chars() {
        let wide = ch == '日';
        let face = FontRef::from_index(if wide { &cjk } else { &mono }, 0).unwrap();
        let id = face.charmap().map(ch);
        assert_ne!(id, 0, "missing {ch}");
        let mut scaler = scale.builder(face).size(16.).hint(true).build();
        let glyph = Render::new(&[Source::Outline])
            .render(&mut scaler, id)
            .unwrap();
        let key = GlyphKey {
            font_id: wide as u32,
            glyph_id: id.into(),
            size_bucket: 64,
        };
        let slot = grid
            .insert_glyph(
                key,
                RasterizedGlyph {
                    width: glyph.placement.width as u16,
                    height: glyph.placement.height as u16,
                    bearing_x: glyph.placement.left as i16,
                    bearing_y: glyph.placement.top as i16 + 4,
                    bytes: &glyph.data,
                },
            )
            .unwrap();
        pattern.push((
            ch,
            advance,
            CellText {
                glyph_pos: [slot.x.into(), slot.y.into()],
                glyph_size: [slot.w.into(), slot.h.into()],
                bearings: [slot.bearing_x, slot.bearing_y],
                color: [255; 4],
                ..Default::default()
            },
        ));
        advance += if wide { 2 } else { 1 };
    }
    for y in 0..ROWS {
        let mut glyphs = Vec::new();
        for start in (0..COLS).step_by(advance) {
            for &(_, dx, mut cell) in &pattern {
                cell.grid_pos = [(start + dx) as u16, y as u16];
                glyphs.push(cell);
            }
        }
        grid.write_row(y as u32, &[CellBg::TRANSPARENT; COLS], &glyphs);
    }
    let uniforms = GridUniforms {
        grid_size: [COLS as u32, ROWS as u32],
        cell_size: [CELL_W as f32, CELL_H as f32],
        ..GridUniforms::zeroed()
    };
    let mut pixels = vec![0; WIDTH * HEIGHT];
    let mut samples = Vec::new();
    for i in 0..110 {
        let start = Instant::now();
        pixels.fill(0);
        grid.render_text(&mut pixels, WIDTH as u32, HEIGHT as u32, &uniforms);
        black_box(&pixels);
        if i >= 10 {
            samples.push(start.elapsed().as_micros());
        }
    }
    samples.sort_unstable();
    for &(ch, dx, _) in &pattern {
        let start = dx * CELL_W;
        let span = if ch == '日' { 2 * CELL_W } else { CELL_W };
        let ink = pixels
            .chunks_exact(WIDTH)
            .take(CELL_H)
            .flat_map(|r| &r[start..start + span])
            .filter(|&&pixel| pixel & 0xffffff != 0)
            .count();
        assert!(ink > 0);
        println!("{ch}: {ink} ink pixels");
    }
    println!(
        "120x36 clear + CPU text, 100 frames: p50 {} us, p95 {} us",
        samples[49], samples[94]
    );
}
