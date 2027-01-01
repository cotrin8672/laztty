use super::*;
use crate::{
    PaneFocus,
    rune_grid::GridPane,
    test_support::{cell_with_colors, warp_device},
};
use bytemuck::Zeroable;
use laztty_display::{
    Cell, Cursor, CursorShape, ExtraCursor, Rgb, SizedText, SizedTextClip, Underline,
    UnderlineStyle,
};
use rune::render::Instance;
use std::rc::Rc;

fn test_device() -> (rune_gpu::Device, rune_gpu::Queue) {
    warp_device()
}

#[test]
fn warp_grid_has_specialized_glyph_pipeline_before_first_draw() {
    let (device, queue) = test_device();
    let grid = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Bgra8Unorm);
    let slots = grid.pipeline.pinned.as_deref().unwrap_or_default();
    assert!(rune::render::DXBC_PINNED.iter().any(|spec| {
        spec.kind == rune::render::Kind::Glyph.as_u32()
            && slots.get(spec.slot).is_some_and(Option::is_some)
    }));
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

impl RuneGrid {
    // Compare caches against an independent font collection, not the process-wide
    // fallback collection populated by other grids and parallel render tests.
    pub(crate) fn isolate_comparison_fonts(&mut self, font: &RuneFont) {
        use rune::text::{FontConfig, TextSystem};

        font.configure(&mut self.runtime);
        let (sans, mono) = self.runtime.font_families();
        self.runtime.text = TextSystem::with_config(FontConfig::new().families(sans, mono));
        self.pipeline.attach_text(&mut self.runtime.text.atlas);
    }
}

#[test]
fn cached_prepare_matches_cold_grid_and_preserves_unaffected_rows() {
    let (device, queue) = test_device();
    let mut cached = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut cached_font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    cached.isolate_comparison_fonts(&cached_font);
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
    let mut nocache = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut nocache_font = RuneFont::new(96, Some("Consolas"), 11., true).unwrap();
    nocache.isolate_comparison_fonts(&nocache_font);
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
    let mut grid = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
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
    let mut grid = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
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
    let mut cached = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut nocache = RuneGrid::new(&device, &queue, rune_gpu::TextureFormat::Rgba8Unorm);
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

#[test]
fn block_cursor_inversions_preserve_draw_and_source_order() {
    fn solid(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
        Instance {
            rect,
            fill,
            params: [0., 0., 0., 1.],
            clip,
            ..Instance::zeroed()
        }
    }
    fn overlap(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        [
            a[0].max(b[0]),
            a[1].max(b[1]),
            a[2].min(b[2]),
            a[3].min(b[3]),
        ]
    }
    fn outline(list: &mut Vec<Instance>, [x, y, w, h]: [f32; 4], fill: [f32; 4], clip: [f32; 4]) {
        for edge in [
            [x, y, w, 1.],
            [x, y + h - 1., w, 1.],
            [x, y, 1., h],
            [x + w - 1., y, 1., h],
        ] {
            list.push(solid(edge, fill, clip));
        }
    }

    let blank = cell(" ");
    let fg = Rgb {
        r: 190,
        g: 160,
        b: 130,
    };
    let mut decorated = cell(" ");
    decorated.fg = fg;
    decorated.underline = Some(Underline {
        style: UnderlineStyle::Single,
        color: None,
    });
    decorated.strikeout = true;
    let mut wide = cell(" ");
    wide.wide = true;
    let cells = [blank, decorated, wide, cell(" ")];
    let clip = [0., 0., 44., 26.];
    let ink = |rgb| rows::color(rgb, true).premul_srgb(1.);

    let underline = solid([12., 22., 10., 1.], ink(fg), clip);
    let strikeout = solid([12., 13., 10., 1.], ink(fg), clip);
    let g0 = Instance {
        rect: [15., 6., 12., 8.],
        clip: [10., 4., 30., 16.],
        fill: [0.1, 0.2, 0.3, 0.5],
        radii: [2., 0., 0., 0.],
        params: [7., 8., 9., 1.],
        ..Instance::zeroed()
    };
    let g1 = Instance {
        rect: [4., 5., 6., 6.],
        clip,
        fill: [0.4, 0.3, 0.2, 0.25],
        params: [1., 2., 3., 4.],
        ..Instance::zeroed()
    };
    let outside = Instance {
        rect: [100., 100., 5., 5.],
        clip,
        fill: [1., 1., 1., 1.],
        ..Instance::zeroed()
    };
    let glyphs = [g0, g1, outside];

    let inactive_border = Rgb {
        r: 11,
        g: 22,
        b: 33,
    };
    let inactive = [(
        Cursor {
            col: 3,
            row: 0,
            shape: CursorShape::Block,
            blinking: false,
        },
        inactive_border,
    )];
    let (fg_a, bg_a, border_a) = (
        Rgb { r: 1, g: 2, b: 3 },
        Rgb { r: 4, g: 5, b: 6 },
        Rgb { r: 7, g: 8, b: 9 },
    );
    let border_b = Rgb {
        r: 10,
        g: 20,
        b: 30,
    };
    let (fg_c, bg_c) = (
        Rgb {
            r: 40,
            g: 50,
            b: 60,
        },
        Rgb {
            r: 70,
            g: 80,
            b: 90,
        },
    );
    let (fg_d, bg_d, border_d) = (
        Rgb {
            r: 101,
            g: 102,
            b: 103,
        },
        Rgb {
            r: 104,
            g: 105,
            b: 106,
        },
        Rgb {
            r: 107,
            g: 108,
            b: 109,
        },
    );
    let extras = [
        ExtraCursor {
            col: 1,
            row: 0,
            shape: CursorShape::Block,
            blinking: false,
            fg: fg_a,
            bg: bg_a,
            border: border_a,
        },
        ExtraCursor {
            col: 0,
            row: 0,
            shape: CursorShape::Beam,
            blinking: false,
            fg: fg_a,
            bg: bg_a,
            border: border_b,
        },
        ExtraCursor {
            col: 2,
            row: 0,
            shape: CursorShape::Block,
            blinking: false,
            fg: fg_c,
            bg: bg_c,
            border: bg_c,
        },
    ];
    let focus = PaneFocus {
        active: [0, 0, 2, 1],
        dividers: Vec::new(),
        backgrounds: Vec::new(),
    };
    let cursors = GridCursors {
        active: Some(GridCursor {
            cursor: Cursor {
                col: 0,
                row: 0,
                shape: CursorShape::Block,
                blinking: false,
            },
            foreground: fg_d,
            background: bg_d,
            border: border_d,
            focused: true,
        }),
        active_position: Some([4.5, 5.25]),
        extra: &extras,
        extra_positions: &[],
        extra_focused: true,
        inactive: &inactive,
        pane: Some(GridPane { focus: &focus }),
        ..Default::default()
    };
    let placement = GridPlacement {
        viewport: (44, 26),
        origin: (2, 3),
    };
    let mut overlays = super::overlays::Overlays::default();
    overlays.prepare(&glyphs, &cells, (4, 1), placement, (10, 20), cursors);

    let inverted = |source: Instance, cursor_clip: [f32; 4], fg: Rgb| {
        let mut selected = source;
        selected.clip = overlap(source.clip, cursor_clip);
        selected.fill = rows::color(fg, true).premul_srgb(source.fill[3]);
        selected
    };
    let a_clip = [12., 3., 22., 23.];
    let c_clip = [22., 3., 42., 23.];
    let d_scope = [2., 3., 22., 23.];
    let d_clip = [4.5, 5.25, 14.5, 23.];
    let mut expected = Vec::new();
    expected.push(strikeout);
    outline(
        &mut expected,
        [32., 3., 10., 20.],
        ink(inactive_border),
        clip,
    );
    expected.push(solid([12., 3., 10., 20.], ink(bg_a), clip));
    expected.push(inverted(underline, a_clip, fg_a));
    expected.push(inverted(g0, a_clip, fg_a));
    expected.push(inverted(strikeout, a_clip, fg_a));
    outline(&mut expected, [12., 3., 10., 20.], ink(border_a), clip);
    expected.push(solid([2., 3., 2., 20.], ink(border_b), clip));
    expected.push(solid([22., 3., 20., 20.], ink(bg_c), clip));
    expected.push(inverted(g0, c_clip, fg_c));
    expected.push(solid([4.5, 5.25, 10., 20.], ink(bg_d), d_scope));
    expected.push(inverted(underline, d_clip, fg_d));
    expected.push(inverted(g1, d_clip, fg_d));
    expected.push(inverted(strikeout, d_clip, fg_d));
    outline(&mut expected, [4.5, 5.25, 10., 20.], ink(border_d), d_scope);

    assert!(overlays.backgrounds.is_empty());
    assert_eq!(overlays.underlines.len(), 1);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&overlays.underlines),
        bytemuck::cast_slice::<_, u8>(std::slice::from_ref(&underline))
    );
    assert_eq!(overlays.top.len(), expected.len());
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&overlays.top),
        bytemuck::cast_slice::<_, u8>(&expected),
        "top overlays must keep decorations, cursor bases, per-cursor inversions and borders in order"
    );
}

#[test]
fn block_cursor_bounds_use_sized_text_union_and_fall_back_to_wide_cells() {
    let mut wide = cell(" ");
    wide.wide = true;
    let cells = [cell(" "), wide, cell(" "), cell(" "), cell(" "), cell(" ")];
    let block = SizedText {
        origin: [0, 0],
        size: [4, 2],
        fraction: [0, 0],
        align: [0, 0],
        text: "A".into(),
        clips: vec![
            SizedTextClip {
                offset: [0, 0],
                size: [1, 1],
            },
            SizedTextClip {
                offset: [2, 1],
                size: [2, 1],
            },
        ],
    };
    let sized = [block];
    let clip = [0., 0., 60., 50.];
    let ink = |rgb| super::rows::color(rgb, true).premul_srgb(1.);
    let bg = cell(" ").bg;
    let border = Rgb {
        r: 12,
        g: 34,
        b: 56,
    };
    let placement = GridPlacement {
        viewport: (60, 50),
        origin: (1, 2),
    };
    let inactive = [(
        Cursor {
            col: 1,
            row: 0,
            shape: CursorShape::Beam,
            blinking: false,
        },
        border,
    )];
    let active = GridCursor {
        cursor: Cursor {
            col: 0,
            row: 0,
            shape: CursorShape::Block,
            blinking: false,
        },
        foreground: border,
        background: bg,
        border: bg,
        focused: true,
    };
    let cursors = GridCursors {
        active: Some(active),
        inactive: &inactive,
        sized_text: &sized,
        ..Default::default()
    };
    let mut overlays = super::overlays::Overlays::default();
    overlays.prepare(&[], &cells, (5, 2), placement, (10, 20), cursors);

    let mut expected = Vec::new();
    for edge in [
        [11., 2., 20., 1.],
        [11., 21., 20., 1.],
        [11., 2., 1., 20.],
        [30., 2., 1., 20.],
    ] {
        expected.push(Instance {
            rect: edge,
            fill: ink(border),
            params: [0., 0., 0., 1.],
            clip,
            ..Instance::zeroed()
        });
    }
    expected.push(Instance {
        rect: [1., 2., 40., 40.],
        fill: ink(bg),
        params: [0., 0., 0., 1.],
        clip,
        ..Instance::zeroed()
    });
    assert_eq!(overlays.top.len(), expected.len());
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&overlays.top),
        bytemuck::cast_slice::<_, u8>(&expected),
        "sized text bounds use the union of all clips while other cells fall back to wide cells"
    );
}

impl RuneGrid {
    pub(crate) fn upload_sequence(&self) -> u64 {
        self.pipeline.prepare_seq()
    }
}
