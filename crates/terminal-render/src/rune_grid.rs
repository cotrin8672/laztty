//! Retained Rune cell rows, drawn into the host's existing composition passes.

use crate::{GridPlacement, PaneFocus, rune_font::RuneFont};
use laztty_display::{Cursor, ExtraCursor, Frame, Rgb, SizedText};
use rune::render::{Instance, Renderer};
use rune::{Cx, El, Env, Runtime, grid};
use std::{ops::Range, rc::Rc};

mod blink;
#[cfg(all(test, feature = "gpu-audit"))]
mod mask_probe;
mod overlays;
#[cfg(all(test, feature = "gpu-audit"))]
pub(crate) use mask_probe::ProbeGlyph;
mod pane_tint;
mod prepare;
mod rows;
pub(crate) mod symbols;
#[cfg(test)]
mod tests;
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
    pub frame: Option<&'a Frame>,
    pub active: Option<GridCursor>,
    pub active_position: Option<[f32; 2]>,
    pub trail: Option<crate::cursor_animation::Trail>,
    pub extra: &'a [ExtraCursor],
    pub extra_positions: &'a [[f32; 2]],
    pub extra_focused: bool,
    pub inactive: &'a [(Cursor, Rgb)],
    pub caret: Option<(u16, u16)>,
    pub selection: &'a [std::ops::RangeInclusive<usize>],
    pub sized_text: &'a [SizedText],
    pub pane: Option<GridPane<'a>>,
}

impl<'a> GridCursors<'a> {
    pub(crate) fn from_frame(frame: &'a Frame, focused: bool) -> Self {
        Self {
            frame: Some(frame),
            active: frame.cursor.map(|cursor| GridCursor {
                cursor,
                foreground: frame.cursor_fg,
                background: frame.cursor_bg,
                border: frame.cursor_border,
                focused,
            }),
            active_position: None,
            trail: None,
            extra: &frame.extra_cursors,
            extra_positions: &[],
            extra_focused: focused,
            inactive: &[],
            caret: frame.input_position,
            selection: &frame.selection,
            sized_text: &frame.sized_text,
            pane: None,
        }
    }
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
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    format: rune_gpu::TextureFormat,
    rows: rows::Cache,
    blink: blink::Blink,
    configure_font: bool,
    viewport: (u32, u32),
    background: Range<u32>,
    foreground: Range<u32>,
    overlays: overlays::Overlays,
    frame_text: Vec<Instance>,
    upload: Vec<Instance>,
    fitted_quads: Vec<rune::text::GlyphQuad>,
    pane_tint: pane_tint::PaneTint,
}

impl RuneGrid {
    pub(crate) fn new(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        format: rune_gpu::TextureFormat,
    ) -> Self {
        let mut runtime = Runtime::new(Scene::default(), view, (1., 1.), Env::new(true, 1.));
        runtime.set_transparent(true);
        let mut pipeline = Renderer::new(device, format);
        // The generic shader can occupy WARP for seconds on its first grid.
        // Prepare Rune's specialized shaders before submitting that frame.
        if device.adapter_info().device_type == rune_gpu::DeviceType::Cpu {
            pipeline.start_pinned(device);
            pipeline.wait_pinned();
        }
        pipeline.attach_text(&mut runtime.text.atlas);
        Self {
            runtime,
            pipeline,
            device: device.clone(),
            queue: queue.clone(),
            format,
            rows: Default::default(),
            blink: Default::default(),
            configure_font: true,
            viewport: (1, 1),
            background: 0..0,
            foreground: 0..0,
            overlays: Default::default(),
            frame_text: Vec::new(),
            upload: Vec::new(),
            fitted_quads: Vec::new(),
            pane_tint: Default::default(),
        }
    }

    pub(crate) fn clear_cache(&mut self) {
        self.rows = Default::default();
        self.blink = Default::default();
        self.configure_font = true;
        self.pane_tint = Default::default();
    }

    #[cfg(all(test, feature = "gpu-audit"))]
    pub(crate) fn text_system(&mut self) -> &mut rune::text::TextSystem {
        &mut self.runtime.text
    }

    #[cfg(all(test, feature = "gpu-audit"))]
    pub(crate) fn cache_state(&self) -> (usize, u32) {
        (
            self.runtime.text.atlas.glyph_entries(),
            self.runtime.text.atlas.page_count() as u32,
        )
    }

    #[cfg(test)]
    pub(crate) fn draw(&mut self, pass: &mut rune_gpu::RenderPass<'_>) {
        self.draw_background_over(pass, None);
        self.draw_text(pass, None);
    }

    pub(crate) fn draw_background_over(
        &mut self,
        pass: &mut rune_gpu::RenderPass<'_>,
        clip: Option<[u32; 4]>,
    ) {
        self.draw_range(pass, clip, self.background.clone());
    }

    pub(crate) fn draw_text(
        &mut self,
        pass: &mut rune_gpu::RenderPass<'_>,
        clip: Option<[u32; 4]>,
    ) {
        if self.draw_range(pass, clip, self.foreground.clone()) {
            self.blink.encoded = true;
        }
    }

    fn draw_range(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        clip: Option<[u32; 4]>,
        range: Range<u32>,
    ) -> bool {
        if range.is_empty() {
            return false;
        }
        let [x, y, w, h] = clip.unwrap_or([0, 0, self.viewport.0, self.viewport.1]);
        let (w, h) = (
            w.min(self.viewport.0.saturating_sub(x)),
            h.min(self.viewport.1.saturating_sub(y)),
        );
        if w > 0 && h > 0 {
            pass.set_scissor_rect(x, y, w, h);
            self.pipeline.draw_range(pass, self.format, range);
            return true;
        }
        false
    }
}
