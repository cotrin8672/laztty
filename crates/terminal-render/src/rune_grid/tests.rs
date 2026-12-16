use super::*;
use crate::{
    PaneFocus,
    rune_grid::GridPane,
    test_support::{cell_with_colors, warp_device},
};
use laztty_core::{Cell, Cursor, CursorShape, Rgb, SizedText, SizedTextClip};
use std::rc::Rc;

fn test_device() -> (wgpu::Device, wgpu::Queue) {
    warp_device()
}

fn cell(text: &str) -> Cell {
    cell_with_colors(
        text,
        Rgb {
            r: 210,
            g: 215,
            b: 225,
        },
        Rgb {
            r: 20,
            g: 22,
            b: 26,
        },
    )
}

#[test]
fn cached_prepare_matches_cold_grid_and_preserves_unaffected_rows() {
    let (device, queue) = test_device();
    let mut cached = RuneGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let mut cached_font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    let (cw, ch) = cached_font.cell_size();
    let (cols, rows) = (16u16, 4u16);
    let placement = GridPlacement {
        viewport: (u32::from(cols) * cw, u32::from(rows) * ch),
        origin: (4, 8),
    };
    let mut cells = vec![cell(" "); usize::from(cols) * usize::from(rows)];
    let row_prefixes = ["a", "b", "c", "d"];
    let row_wide = ["日", "本", "語", "文"];
    let row_tail = ["\u{e0b0}", "\u{e0b2}", "🚀", "\u{e0b4}"];
    for r in 0..usize::from(rows) {
        let base = r * usize::from(cols);
        for (i, s) in [
            row_prefixes[r],
            " ",
            "=",
            ">",
            " ",
            ";",
            " ",
            "!",
            row_wide[r],
            "",
            " ",
            row_tail[r],
        ]
        .into_iter()
        .enumerate()
        {
            cells[base + i] = cell(s);
        }
        cells[base + 11].bold = true;
        cells[base + 8].wide = true;
        cells[base + 9].wide_spacer = true;
    }
    let focus = PaneFocus {
        active: [0, 0, 16, 2],
        dividers: Vec::new(),
        backgrounds: Vec::new(),
    };
    let (default_bg, default_fg) = (cells[0].bg, cells[0].fg);
    let make_cursors = |caret: Option<(u16, u16)>, with_focus: bool| GridCursors {
        caret,
        active: caret.map(|(col, row)| GridCursor {
            cursor: Cursor {
                col,
                row,
                shape: CursorShape::Block,
                blinking: false,
            },
            background: default_bg,
            foreground: default_fg,
            border: default_fg,
            focused: true,
        }),
        pane: with_focus.then_some(GridPane { focus: &focus }),
        ..Default::default()
    };

    cached
        .prepare(
            &mut cached_font,
            &cells,
            cols,
            rows,
            placement,
            make_cursors(Some((0, 0)), false),
        )
        .unwrap();
    let row0_narrow = Rc::clone(&cached.runtime.state.narrow[0]);
    let row0_pinned = Rc::clone(&cached.runtime.state.pinned[0]);
    assert!(
        row0_pinned.drawn.borrow().is_some(),
        "row 0 must populate DrawnTiles before eviction flush"
    );

    // Moving caret onto an isolated punctuation cell (`;`, col 5) must NOT invalidate row 0!
    cached
        .prepare(
            &mut cached_font,
            &cells,
            cols,
            rows,
            placement,
            make_cursors(Some((5, 0)), false),
        )
        .unwrap();
    assert!(Rc::ptr_eq(&cached.runtime.state.narrow[0], &row0_narrow));
    assert!(Rc::ptr_eq(&cached.runtime.state.pinned[0], &row0_pinned));

    // Now step through: split ligature under caret (col 2), pane focus dimming, and 2 distinct scrolls.
    // `nocache` replays the same frame sequence with tile caching disabled so image/text atlases match bit-for-bit.
    let mut nocache = RuneGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let mut nocache_font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    for seed in [Some((0, 0)), Some((5, 0))] {
        for row in nocache
            .runtime
            .state
            .narrow
            .iter()
            .chain(&nocache.runtime.state.pinned)
        {
            row.drawn.borrow_mut().take();
        }
        nocache
            .prepare(
                &mut nocache_font,
                &cells,
                cols,
                rows,
                placement,
                make_cursors(seed, false),
            )
            .unwrap();
    }
    let mut compare = |label: &str, cells: &[Cell], cursors: GridCursors<'_>| {
        cached
            .prepare(&mut cached_font, cells, cols, rows, placement, cursors)
            .unwrap();
        for row in nocache
            .runtime
            .state
            .narrow
            .iter()
            .chain(&nocache.runtime.state.pinned)
        {
            row.drawn.borrow_mut().take();
        }
        nocache
            .prepare(&mut nocache_font, cells, cols, rows, placement, cursors)
            .unwrap();
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&cached.frame_text),
            bytemuck::cast_slice::<_, u8>(&nocache.frame_text),
            "{label}: frame_text"
        );
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&cached.overlays.backgrounds),
            bytemuck::cast_slice::<_, u8>(&nocache.overlays.backgrounds),
            "{label}: backgrounds"
        );
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&cached.overlays.underlines),
            bytemuck::cast_slice::<_, u8>(&nocache.overlays.underlines),
            "{label}: underlines"
        );
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&cached.overlays.top),
            bytemuck::cast_slice::<_, u8>(&nocache.overlays.top),
            "{label}: top"
        );
    };

    compare(
        "caret_on_ligature",
        &cells,
        make_cursors(Some((2, 0)), false),
    );
    compare("pane_focus_dimmed", &cells, make_cursors(None, true));
    // Rows 0 and 1 stayed active across the toggle while unaffected tiles kept cached DrawnTiles.
    let _ = tiles::take_tile_cache_hits_for_test();
    cells.rotate_left(usize::from(cols));
    compare(
        "scrolled_shifted_tiles_1",
        &cells,
        make_cursors(Some((0, 0)), true),
    );
    assert!(
        tiles::take_tile_cache_hits_for_test() > 0,
        "scrolled distinct rows must reuse cached DrawnTiles"
    );
    cells.rotate_left(usize::from(cols));
    compare(
        "scrolled_shifted_tiles_2",
        &cells,
        make_cursors(Some((2, 1)), true),
    );
    assert!(
        tiles::take_tile_cache_hits_for_test() > 0,
        "second scroll must reuse cached DrawnTiles"
    );
    compare(
        "unfocused_after_scroll",
        &cells,
        make_cursors(Some((2, 1)), false),
    );
}

#[test]
fn sized_text_skips_negative_columns_and_draws_visible_cells() {
    let (device, queue) = test_device();
    let mut grid = RuneGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let mut font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    let (cw, ch) = font.cell_size();
    let (cols, rows) = (4u16, 1u16);
    let cells = vec![cell(""); usize::from(cols) * usize::from(rows)];
    let placement = GridPlacement {
        viewport: (u32::from(cols) * cw, ch),
        origin: (0, 0),
    };
    let block = SizedText {
        origin: [-1, 0],
        size: [3, 1],
        fraction: [0, 0],
        align: [0, 0],
        text: "ABC".into(),
        clips: vec![SizedTextClip {
            offset: [0, 0],
            size: [3, 1],
        }],
    };
    grid.prepare(
        &mut font,
        &cells,
        cols,
        rows,
        placement,
        GridCursors {
            sized_text: std::slice::from_ref(&block),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !grid.frame_text.is_empty(),
        "negative origin must skip only the offscreen column, not the visible cells"
    );
}

#[test]
fn sized_text_right_overflow_does_not_read_the_next_row() {
    let (device, queue) = test_device();
    let mut grid = RuneGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let mut font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    let (cw, ch) = font.cell_size();
    let (cols, rows) = (4u16, 2u16);
    // Equal cells expose a run that accidentally continues into the next row.
    let cells = vec![cell(""); usize::from(cols) * usize::from(rows)];
    let placement = GridPlacement {
        viewport: (4 * cw, 2 * ch),
        origin: (0, 0),
    };
    let block = SizedText {
        origin: [3, 0],
        size: [3, 1],
        fraction: [0, 0],
        align: [0, 0],
        text: "ABC".into(),
        clips: vec![SizedTextClip {
            offset: [0, 0],
            size: [3, 1],
        }],
    };
    grid.prepare(
        &mut font,
        &cells,
        cols,
        rows,
        placement,
        GridCursors {
            sized_text: std::slice::from_ref(&block),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!grid.frame_text.is_empty(), "the last cell must still draw");
    for glyph in &grid.frame_text {
        assert_eq!(
            glyph.clip,
            [(3 * cw) as f32, 0., (4 * cw) as f32, ch as f32],
            "the text clip must stay inside the last cell of the first row"
        );
    }
}

#[test]
fn cached_tiles_invalidate_on_atlas_eviction() {
    let (device, queue) = test_device();
    let mut cached = RuneGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let mut nocache = RuneGrid::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let mut cached_font = RuneFont::new(96, Some("Consolas"), 64., true).unwrap();
    let mut nocache_font = RuneFont::new(96, Some("Consolas"), 64., true).unwrap();
    let (cw, ch) = cached_font.cell_size();
    let (cols, rows) = (32u16, 16u16);
    let placement = GridPlacement {
        viewport: (u32::from(cols) * cw, u32::from(rows) * ch),
        origin: (0, 0),
    };
    let col_count = usize::from(cols);
    let total = col_count * usize::from(rows);
    let initial_cells: Vec<Cell> = (0..total)
        .map(|i| {
            let ch = char::from_u32(0x4e00 + i as u32).unwrap();
            let mut c = cell(&ch.to_string());
            c.wide = true;
            c
        })
        .collect();

    let clear_drawn = |grid: &RuneGrid| {
        for row in grid
            .runtime
            .state
            .narrow
            .iter()
            .chain(&grid.runtime.state.pinned)
        {
            row.drawn.borrow_mut().take();
        }
    };

    let run_both = |cached: &mut RuneGrid,
                    nocache: &mut RuneGrid,
                    cached_font: &mut RuneFont,
                    nocache_font: &mut RuneFont,
                    cells: &[Cell]| {
        cached
            .prepare(
                cached_font,
                cells,
                cols,
                rows,
                placement,
                GridCursors::default(),
            )
            .unwrap();
        clear_drawn(nocache);
        nocache
            .prepare(
                nocache_font,
                cells,
                cols,
                rows,
                placement,
                GridCursors::default(),
            )
            .unwrap();
    };

    // Populate initial cached rows, keeping row 0 alive through all eviction frames.
    run_both(
        &mut cached,
        &mut nocache,
        &mut cached_font,
        &mut nocache_font,
        &initial_cells,
    );
    let row0_pinned = Rc::clone(&cached.runtime.state.pinned[0]);
    assert!(
        row0_pinned.drawn.borrow().is_some(),
        "row 0 must populate DrawnTiles before eviction flush"
    );

    // Keep row 0 identical so its Rc<Row> and DrawnTiles survive while rows 1.. evict pages.
    let mut batch = 0u32;
    while cached.runtime.text.atlas.resets() == 0 && batch < 32 {
        let offset = 0x4f00 + batch * total as u32;
        let mut flush_cells = initial_cells.clone();
        for (i, slot) in flush_cells.iter_mut().enumerate().skip(col_count) {
            let ch = char::from_u32(offset + i as u32).unwrap_or('A');
            let mut c = cell(&ch.to_string());
            c.wide = true;
            *slot = c;
        }
        run_both(
            &mut cached,
            &mut nocache,
            &mut cached_font,
            &mut nocache_font,
            &flush_cells,
        );
        assert!(
            Rc::ptr_eq(&cached.runtime.state.pinned[0], &row0_pinned),
            "row 0 Rc<Row> must remain retained across flush batch {batch}"
        );
        batch += 1;
    }
    assert!(
        cached.runtime.text.atlas.resets() > 0,
        "expected atlas eviction after {batch} large-glyph frames"
    );

    // First post-eviction frame must invalidate stale UVs on retained row 0 and re-render cleanly.
    let mut scrolled = initial_cells;
    scrolled.rotate_left(col_count);
    let _ = tiles::take_tile_cache_hits_for_test();
    cached
        .prepare(
            &mut cached_font,
            &scrolled,
            cols,
            rows,
            placement,
            GridCursors::default(),
        )
        .unwrap();
    assert_eq!(
        tiles::take_tile_cache_hits_for_test(),
        0,
        "atlas eviction must invalidate retained row 0 DrawnTiles"
    );
    clear_drawn(&nocache);
    nocache
        .prepare(
            &mut nocache_font,
            &scrolled,
            cols,
            rows,
            placement,
            GridCursors::default(),
        )
        .unwrap();
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&cached.frame_text),
        bytemuck::cast_slice::<_, u8>(&nocache.frame_text),
        "post-eviction scrolled frame_text must match uncached"
    );

    // Next stable frame with unchanged atlas must hit DrawnTiles again.
    let _ = tiles::take_tile_cache_hits_for_test();
    run_both(
        &mut cached,
        &mut nocache,
        &mut cached_font,
        &mut nocache_font,
        &scrolled,
    );
    assert!(
        tiles::take_tile_cache_hits_for_test() > 0,
        "retained post-eviction rows must populate and hit DrawnTiles"
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&cached.frame_text),
        bytemuck::cast_slice::<_, u8>(&nocache.frame_text),
        "post-eviction steady frame_text must match uncached"
    );
}
