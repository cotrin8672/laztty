//! Retained Rune cell rows, drawn into the host's existing composition passes.
use crate::{GridPlacement, PaneFocus, rune_font::RuneFont};
use laztty_core::{Cell, Cursor, ExtraCursor, Rgb, SizedText};
use rune::render::{Instance, KIND_GLYPH, Renderer};
use rune::{Cx, El, Env, Runtime, grid};
use std::{ops::Range, rc::Rc};
use windows::{Win32::Foundation::E_INVALIDARG, core::Result};

#[cfg(test)]
mod mask_probe;
mod overlays;
#[cfg(test)]
pub(crate) use mask_probe::ProbeGlyph;
mod pane_tint;
mod rows;
pub(crate) mod symbols;
mod tiles;

#[derive(Clone, Copy)]
pub(crate) struct GridCursor {
    pub cursor: Cursor,
    pub foreground: Rgb,
    pub background: Rgb,
    pub border: Rgb,
    pub focused: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct GridCursors<'a> {
    pub active: Option<GridCursor>,
    pub active_position: Option<[f32; 2]>,
    pub extra: &'a [ExtraCursor],
    pub extra_positions: &'a [[f32; 2]],
    pub extra_focused: bool,
    pub inactive: &'a [(Cursor, Rgb)],
    pub caret: Option<(u16, u16)>,
    pub selection: &'a [std::ops::RangeInclusive<usize>],
    pub sized_text: &'a [SizedText],
    pub pane: Option<GridPane<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct GridPane<'a> {
    pub focus: &'a PaneFocus,
}

#[derive(Default)]
struct Scene {
    narrow: Vec<Rc<rows::Row>>,
    pinned: Vec<Rc<rows::Row>>,
    cols: u16,
    cell: (u32, u32),
    row_stride: u32,
}

impl Scene {
    pub(super) fn row_pitch(&self) -> u32 {
        self.row_stride.max(self.cell.1)
    }
}

fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
    let (cw, pitch) = (s.cell.0 as f32, s.row_pitch() as f32);
    let layer = |rows: &[Rc<rows::Row>]| {
        let grid_rows = rows.iter().map(|row| Rc::clone(&row.grid)).collect();
        grid(s.cols, cw, pitch, grid_rows)
            .absolute(0., 0.)
            .size(f32::from(s.cols) * cw, rows.len() as f32 * pitch)
    };
    rune::el()
        .w_full()
        .h_full()
        .child(layer(&s.narrow))
        .child(layer(&s.pinned))
}

pub(crate) struct RuneGrid {
    runtime: Runtime<Scene>,
    pipeline: Renderer,
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    rows: rows::Cache,
    configure_font: bool,
    viewport: (u32, u32),
    background: Range<u32>,
    foreground: Range<u32>,
    overlays: overlays::Overlays,
    frame_text: Vec<Instance>,
    fitted_quads: Vec<rune::text::GlyphQuad>,
    pane_tint: pane_tint::PaneTint,
}

impl RuneGrid {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Self {
        let mut runtime = Runtime::new(Scene::default(), view, (1., 1.), Env::new(true, 1.));
        runtime.set_transparent(true);
        let pipeline = Renderer::new(device, format);
        pipeline.attach_text(&mut runtime.text.atlas);
        Self {
            runtime,
            pipeline,
            device: device.clone(),
            queue: queue.clone(),
            format,
            rows: Default::default(),
            configure_font: true,
            viewport: (1, 1),
            background: 0..0,
            foreground: 0..0,
            overlays: Default::default(),
            frame_text: Vec::new(),
            fitted_quads: Vec::new(),
            pane_tint: Default::default(),
        }
    }
    pub(crate) fn clear_cache(&mut self) {
        self.rows = Default::default();
        self.configure_font = true;
        self.pane_tint = Default::default();
    }
    #[cfg(test)]
    pub(crate) fn text_system(&mut self) -> &mut rune::text::TextSystem {
        &mut self.runtime.text
    }

    #[cfg(test)]
    pub(crate) fn cache_state(&self) -> (usize, u32) {
        (
            self.runtime.text.atlas.glyph_entries(),
            self.runtime.text.atlas.page_count() as u32,
        )
    }

    pub(crate) fn prepare(
        &mut self,
        font: &mut RuneFont,
        cells: &[Cell],
        cols: u16,
        rows: u16,
        p: GridPlacement,
        cursors: GridCursors<'_>,
    ) -> Result<()> {
        self.prepare_with_stride(font, cells, (cols, rows), p, cursors, 0)
    }

    pub(crate) fn prepare_with_stride(
        &mut self,
        font: &mut RuneFont,
        cells: &[Cell],
        (cols, rows): (u16, u16),
        p: GridPlacement,
        cursors: GridCursors<'_>,
        row_stride: u32,
    ) -> Result<()> {
        if cols == 0 || rows == 0 || cells.len() < usize::from(cols) * usize::from(rows) {
            return Err(E_INVALIDARG.into());
        }
        if self.configure_font {
            font.configure(&mut self.runtime);
            self.configure_font = false;
        }
        let size = font.cell_size();
        font.begin_frame();
        let mut scene = std::mem::take(&mut self.runtime.state);
        let row_change = rune::text::lend(&mut self.runtime.text, || {
            self.rows
                .update(&mut scene, font, cells, cols, rows, cursors)
        });
        self.runtime.state = scene;
        let scene = &mut self.runtime.state;
        let geometry_change =
            (scene.cols, scene.cell, scene.row_stride) != (cols, size, row_stride);
        scene.cols = cols;
        scene.cell = size;
        scene.row_stride = row_stride;
        let pitch = scene.row_pitch();
        // Lay out the entire pane, including the overscan row. Its on-screen
        // origin changes during scrolling and splitting without changing layout.
        self.runtime.set_viewport(
            (
                f32::from(cols) * size.0 as f32,
                f32::from(rows) * pitch as f32,
            ),
            1.,
        );
        self.viewport = p.viewport;
        if row_change || geometry_change {
            self.runtime.invalidate();
        }
        self.runtime.frame(0.);
        let rt = &mut self.runtime;
        // Use Rune's glyph mask coverage directly when compositing terminal text.
        // Its default Chromium correction lightens the edges of light text.
        for item in &mut rt.instances {
            if item.params[1] == KIND_GLYPH {
                item.params[3] = 1.;
            }
        }
        let has_tiles = rt
            .state
            .narrow
            .iter()
            .chain(&rt.state.pinned)
            .any(|row| !row.tiles.is_empty());
        let text = if has_tiles
            || !cursors.sized_text.is_empty()
            || cursors.pane.is_some()
            || p.origin != (0, 0)
        {
            self.frame_text.clone_from(&rt.instances);
            if cursors.pane.is_some() {
                self.pane_tint
                    .apply(&mut self.frame_text, rt, font, cells, cursors);
            }
            if has_tiles {
                let scene = std::mem::take(&mut rt.state);
                tiles::append(
                    &mut self.frame_text,
                    &scene,
                    rt,
                    &mut self.fitted_quads,
                    cursors,
                    &mut self.pane_tint,
                );
                rt.state = scene;
            }
            if !cursors.sized_text.is_empty() {
                tiles::append_sized(
                    &mut self.frame_text,
                    rt,
                    font,
                    cells,
                    &mut self.fitted_quads,
                    cursors,
                    &mut self.pane_tint,
                );
            }
            let (dx, dy) = (p.origin.0 as f32, p.origin.1 as f32);
            for item in &mut self.frame_text {
                item.rect[0] += dx;
                item.rect[1] += dy;
                item.clip[0] += dx;
                item.clip[1] += dy;
                item.clip[2] += dx;
                item.clip[3] += dy;
            }
            &self.frame_text
        } else {
            &rt.instances
        };
        self.overlays
            .prepare(text, cells, (cols, rows), p, size, cursors);
        self.pipeline
            .upload_images(&self.device, &self.queue, &mut rt.images);
        let ranges = self.pipeline.prepare_lists(
            &self.device,
            &self.queue,
            &mut rt.text.atlas,
            &[
                &self.overlays.backgrounds,
                &self.overlays.underlines,
                text,
                &self.overlays.top,
            ],
            p.viewport,
        );
        self.background = ranges[0].clone();
        self.foreground = ranges[1].start..ranges[3].end;
        Ok(())
    }

    pub(crate) fn draw(&mut self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw_background(pass);
        self.draw_text(pass, None);
    }
    pub(crate) fn draw_background(&mut self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw_background_over(pass, None);
    }
    pub(crate) fn draw_background_over(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        clip: Option<[u32; 4]>,
    ) {
        self.draw_range(pass, clip, self.background.clone());
    }
    pub(crate) fn draw_text(&mut self, pass: &mut wgpu::RenderPass<'_>, clip: Option<[u32; 4]>) {
        self.draw_range(pass, clip, self.foreground.clone());
    }
    fn draw_range(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        clip: Option<[u32; 4]>,
        range: Range<u32>,
    ) {
        if range.is_empty() {
            return;
        }
        let [x, y, w, h] = clip.unwrap_or([0, 0, self.viewport.0, self.viewport.1]);
        let (w, h) = (
            w.min(self.viewport.0.saturating_sub(x)),
            h.min(self.viewport.1.saturating_sub(y)),
        );
        if w > 0 && h > 0 {
            pass.set_scissor_rect(x, y, w, h);
            self.pipeline.draw_range(pass, self.format, range);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PaneFocus, rune_grid::GridPane};
    use laztty_core::{Cursor, CursorShape, Rgb};
    use std::rc::Rc;

    fn test_device() -> (wgpu::Device, wgpu::Queue) {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: true,
            ..Default::default()
        }))
        .expect("WARP adapter");
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .expect("WARP device")
    }

    fn cell(text: &str) -> Cell {
        Cell {
            text: text.into(),
            fg: Rgb {
                r: 210,
                g: 215,
                b: 225,
            },
            bg: Rgb {
                r: 20,
                g: 22,
                b: 26,
            },
            default_background: true,
            bold: false,
            italic: false,
            underline: None,
            strikeout: false,
            wide: false,
            wide_spacer: false,
        }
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
}
