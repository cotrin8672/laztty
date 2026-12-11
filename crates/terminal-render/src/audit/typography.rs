use super::{PAD_X, PAD_Y, STRIDE, TILE_COLS, TILE_H, TILE_W, read_texture, reference::Reference};
use crate::{
    FrameOverlays, Renderer,
    trial::{HiddenWindow, fixture},
};
use laztty_core::Frame;
use rune::text::{TextLayout, resolved_family_of};
use std::sync::Arc;
use windows::core::{Result, w};

const LINES: [(&str, bool); 4] = [
    ("Build", true),
    ("Workspace", true),
    ("$ cargo check", false),
    ("?? tests/panes.rs", false),
];

fn blank_frame(cols: usize, rows: usize) -> Frame {
    let mut frame = fixture();
    let mut blank = frame.cells[0].clone();
    blank.text.clear();
    frame.cols = cols as u16;
    frame.rows = rows as u16;
    frame.cells = Arc::new(vec![blank; cols * rows]);
    frame
}

fn ink(pixels: &[[u8; 4]], stride: u32, origin: (u32, u32), size: (u32, u32)) -> Vec<u8> {
    (origin.1..origin.1 + size.1)
        .flat_map(|y| {
            let start = (y * stride + origin.0) as usize;
            pixels[start..start + size.0 as usize].iter().map(|p| p[3])
        })
        .collect()
}

fn vertical_ink(mask: &[u8], width: u32) -> Option<(usize, usize)> {
    let mut rows = mask
        .chunks_exact(width as usize)
        .enumerate()
        .filter_map(|(row, ink)| ink.iter().any(|&a| a >= 16).then_some(row));
    let top = rows.next()?;
    Some((top, rows.next_back().unwrap_or(top)))
}

fn rendered_ink(renderer: &mut Renderer, frame: &Frame, cards: bool) -> Result<Vec<u8>> {
    renderer.set_pane_cards(cards);
    let inset = renderer.card_inset();
    let (cw, ch) = renderer.cell_size();
    let (width, height) = (u32::from(frame.cols) * cw, u32::from(frame.rows) * ch);
    let target_width = width + 2 * inset;
    renderer.resize(target_width, height + 2 * inset, renderer.glyphs.dpi())?;
    let foreground = renderer.readback_texture();
    let background = renderer.readback_texture();
    renderer.render_with_cursors(
        frame,
        true,
        &foreground.create_view(&Default::default()),
        Some(&background.create_view(&Default::default())),
        FrameOverlays::default(),
    )?;
    let pixels = read_texture(renderer, &foreground)?;
    Ok(ink(&pixels, target_width, (inset, inset), (width, height)))
}

#[test]
#[ignore = "requires a Windows composition device, DX12 readback and both installed test fonts"]
fn command_line_ascii_draws_at_the_fonts_natural_size() -> Result<()> {
    let cols = LINES.iter().map(|(line, _)| line.len()).max().unwrap();
    let mut frame = blank_frame(cols, LINES.len());
    let mut letters = Vec::new();
    for (row, (line, bold)) in LINES.into_iter().enumerate() {
        for (col, letter) in line.char_indices().filter(|(_, c)| !c.is_whitespace()) {
            let cell = &mut frame.cells_mut()[row * cols + col];
            cell.text.push(letter);
            cell.bold = bold;
            letters.push((row, col, letter));
        }
    }
    // Blank guard cells keep each unscaled reference glyph separate.
    let mut grid = blank_frame(STRIDE, letters.len().div_ceil(TILE_COLS) * TILE_H);
    let raw_cells: Vec<_> = letters
        .iter()
        .enumerate()
        .map(|(i, &(row, col, _))| {
            let (x, y) = (
                i % TILE_COLS * TILE_W + PAD_X,
                i / TILE_COLS * TILE_H + PAD_Y,
            );
            grid.cells_mut()[y * STRIDE + x] = frame.cells[row * cols + col].clone();
            (x as u32, y as u32)
        })
        .collect();

    for (family, points) in [("Cascadia Mono", 12.), ("UDEV Gothic 35NFLG", 11.)] {
        let window = HiddenWindow::new(w!("terminal typography readback"))?;
        let dpi = 96;
        // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
        let mut renderer =
            unsafe { Renderer::new(window.0.0 as isize, dpi, 0., Some(family), points)? };
        renderer.set_synthetic_bold(true);
        let cell @ (cw, ch) = renderer.cell_size();
        let raw_stride = STRIDE as u32 * cw;
        renderer.resize(raw_stride, u32::from(grid.rows) * ch, dpi)?;
        let (reference, glyphs) =
            Reference::new(&renderer).draw(&renderer, &grid, letters.len())?;
        assert!(glyphs.iter().all(|glyph| glyph.contained && !glyph.missing));

        let _webview_layer = renderer.add_terminal_webview()?;
        let no_cards = rendered_ink(&mut renderer, &frame, false)?;
        let cards = rendered_ink(&mut renderer, &frame, true)?;
        assert!(
            cards == no_cards,
            "{family} card and plain text pixels differ"
        );
        let style = renderer.glyphs.style(false, false);
        let layout = renderer
            .body
            .text_system()
            .layout_rich("M", &[], style, 1., None);
        assert_eq!(
            resolved_family_of(&TextLayout::Single(layout)).as_deref(),
            Some(family)
        );
        let stride = cols * cw as usize;
        for (&(row, col, letter), &(x, y)) in letters.iter().zip(&raw_cells) {
            let expected = ink(&reference, raw_stride, (x * cw, y * ch), cell);
            let actual: Vec<_> = (row * ch as usize..(row + 1) * ch as usize)
                .flat_map(|scanline| {
                    let start = scanline * stride + col * cw as usize;
                    cards[start..start + cw as usize].iter().copied()
                })
                .collect();
            let expected_vertical = vertical_ink(&expected, cw);
            let actual_vertical = vertical_ink(&actual, cw);
            let context = (family, LINES[row].0, col, letter);
            assert!(
                expected_vertical.is_some(),
                "{context:?} has an empty reference mask"
            );
            assert_eq!(
                actual_vertical, expected_vertical,
                "{context:?} text changed size or baseline"
            );
            // Adjacent question marks can use contextual horizontal spacing.
            if !LINES[row].0.starts_with("??") || col >= 2 {
                assert!(actual == expected, "{context:?} differs from raw Rune ink");
            }
        }
    }
    Ok(())
}
