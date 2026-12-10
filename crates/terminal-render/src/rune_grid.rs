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
