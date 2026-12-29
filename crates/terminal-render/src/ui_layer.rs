//! Retained Rune UI layer drawn over the window backdrop beside the terminal.

use crate::Renderer;
use rune::{Cursor, Cx, El, Env, Runtime, Tx, render::Renderer as RuneRenderer};
use std::{
    any::Any,
    rc::Rc,
    time::{Duration, Instant},
};

type UiView = Rc<dyn Fn(&UiState, &mut Cx<UiState>) -> El>;

/// Host state and view function for a retained Rune UI tree.
pub struct UiState {
    host: Box<dyn Any>,
    pub media: crate::UiMedia,
    view: UiView,
    scroll_request: Rc<std::cell::RefCell<Option<String>>>,
}

impl UiState {
    pub fn new(host: impl Any, view: impl Fn(&UiState, &mut Cx<UiState>) -> El + 'static) -> Self {
        Self {
            host: Box::new(host),
            media: crate::UiMedia::default(),
            view: Rc::new(view),
            scroll_request: Rc::new(std::cell::RefCell::new(None)),
        }
    }

    /// Borrow the host state, for views that render from their own script value.
    pub fn host<T: Any>(&self) -> &T {
        self.host
            .downcast_ref::<T>()
            .expect("UiState host type mismatch")
    }

    /// Ask for the keyed element to be revealed after the next frame renders.
    pub fn request_scroll_into_view(&self, key: String) {
        *self.scroll_request.borrow_mut() = Some(key);
    }

    fn take_scroll_request(&self) -> Option<String> {
        self.scroll_request.borrow_mut().take()
    }
}

fn ui_view(state: &UiState, cx: &mut Cx<UiState>) -> El {
    state.media.begin(cx.env().scale);
    let el = (state.view)(state, cx);
    state.media.finish();
    el
}

/// Where the UI layer appears in physical client pixels and its physical scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiPlacement {
    /// x, y, width, height in physical client pixels.
    pub rect: [u32; 4],
    /// Physical pixels per logical point.
    pub scale: f32,
}

impl UiPlacement {
    fn valid(self) -> bool {
        self.rect[2] > 0 && self.rect[3] > 0 && self.scale.is_finite() && self.scale > 0.0
    }
}

/// One pointer input in physical client pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiPointer {
    Move { x: f32, y: f32 },
    Down { x: f32, y: f32 },
    Up { x: f32, y: f32 },
    Middle { x: f32, y: f32, down: bool },
    Leave,
    Cancel,
    Wheel { x: f32, y: f32, delta_y: f32 },
}

impl UiPointer {
    fn position(self) -> Option<(f32, f32)> {
        match self {
            Self::Move { x, y }
            | Self::Down { x, y }
            | Self::Up { x, y }
            | Self::Middle { x, y, .. }
            | Self::Wheel { x, y, .. } => Some((x, y)),
            Self::Leave | Self::Cancel => None,
        }
    }
}

/// Whether the UI consumed a pointer input and the cursor it requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct UiPointerResult {
    pub consumed: bool,
    pub cursor: Cursor,
}

pub(crate) struct UiLayer {
    runtime: Runtime<UiState>,
    pipeline: RuneRenderer,
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    format: rune_gpu::TextureFormat,
    uploaded: bool,
    dirty: bool,
    applied: Option<UiPlacement>,
    applied_window: (u32, u32),
    last_frame: Instant,
    last_commits: u64,
    animating: bool,
    shifted: Vec<rune::render::Instance>,
    instance_count: u32,
    captured: bool,
    hovering: bool,
    #[cfg(test)]
    uploads: u64,
}

#[cfg(test)]
thread_local! {
    static CREATED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn created_runtimes() -> usize {
    CREATED.with(std::cell::Cell::get)
}

impl UiLayer {
    pub(crate) fn new(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        format: rune_gpu::TextureFormat,
        state: UiState,
    ) -> Self {
        #[cfg(test)]
        CREATED.with(|count| count.set(count.get() + 1));
        let mut runtime = Runtime::new(state, ui_view, (1.0, 1.0), Env::new(true, 1.0));
        runtime.set_transparent(true);
        runtime.core_mut().set_autoscroll_enabled(false);
        runtime.set_system_reduced_motion(runtime.state.media.reduced_motion());
        let mut pipeline = RuneRenderer::new(device, format);
        // The generic shader can occupy WARP for seconds on its first draw.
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
            uploaded: false,
            dirty: true,
            applied: None,
            applied_window: (0, 0),
            last_frame: Instant::now(),
            last_commits: 0,
            animating: false,
            shifted: Vec::new(),
            instance_count: 0,
            captured: false,
            hovering: false,
            #[cfg(test)]
            uploads: 0,
        }
    }

    pub(crate) fn into_state(self) -> UiState {
        self.runtime.state
    }

    pub(crate) fn update(&mut self, f: impl FnOnce(&mut dyn Any, &mut Tx) -> bool) -> bool {
        let mut changed = false;
        self.runtime.update_if(|state, tx| {
            changed = f(&mut *state.host, tx);
            changed
        });
        if changed {
            self.dirty = true;
        }
        changed
    }

    pub(crate) fn prepare(&mut self, placement: UiPlacement, window: (u32, u32), now: Instant) {
        if !placement.valid() {
            self.applied = None;
            return;
        }
        let geometry_changed = self.applied != Some(placement) || self.applied_window != window;
        if self.applied != Some(placement) {
            let viewport = (
                placement.rect[2] as f32 / placement.scale,
                placement.rect[3] as f32 / placement.scale,
            );
            self.runtime.set_viewport(viewport, placement.scale);
        }
        self.applied = Some(placement);
        self.applied_window = window;
        if geometry_changed {
            self.dirty = true;
        }
        let elapsed = now.saturating_duration_since(self.last_frame);
        let dt = if self.uploaded {
            elapsed.as_secs_f64().min(0.25)
        } else {
            0.0
        };
        self.last_frame = now;
        if self.runtime.state.media.step(self.runtime.clock() + dt) {
            self.runtime.update(|_, _| {});
            self.dirty = true;
        }
        let mut frame_animating = self.runtime.frame(dt);
        if let Some(key) = self.runtime.state.take_scroll_request() {
            self.runtime.update(|_, tx| {
                tx.scroll_into_view(key);
            });
            frame_animating |= self.runtime.frame(1.0 / 60.0);
            self.dirty = true;
        }
        self.pipeline
            .set_spatial_nodes(self.runtime.spatial_nodes());
        let animating =
            frame_animating || self.runtime.animating() || self.runtime.state.media.active();
        let commits = self.runtime.stats.commits;
        let should_upload = !self.uploaded
            || self.dirty
            || commits != self.last_commits
            || animating
            || self.animating
            || self.instance_count != self.runtime.instances.len() as u32;
        if should_upload {
            self.upload(placement, window);
        }
        self.last_commits = commits;
        self.animating = animating;
    }

    fn upload(&mut self, placement: UiPlacement, window: (u32, u32)) {
        let (ox, oy) = (placement.rect[0] as f32, placement.rect[1] as f32);
        self.shifted.clear();
        self.shifted.reserve(self.runtime.instances.len());
        for source in &self.runtime.instances {
            let mut item = *source;
            item.rect[0] += ox;
            item.rect[1] += oy;
            item.clip[0] += ox;
            item.clip[1] += oy;
            item.clip[2] += ox;
            item.clip[3] += oy;
            self.shifted.push(item);
        }
        self.pipeline
            .upload_images(&self.device, &self.queue, &mut self.runtime.images);
        self.pipeline.prepare(
            &self.device,
            &self.queue,
            &mut self.runtime.text.atlas,
            &self.shifted,
            window,
        );
        self.instance_count = self.shifted.len() as u32;
        self.uploaded = true;
        self.dirty = false;
        #[cfg(test)]
        {
            self.uploads += 1;
        }
    }

    pub(crate) fn draw(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        placement: UiPlacement,
        viewport: (u32, u32),
    ) {
        if !self.uploaded || self.instance_count == 0 || self.applied != Some(placement) {
            return;
        }
        let [x, y, w, h] = placement.rect;
        let x = x.min(viewport.0);
        let y = y.min(viewport.1);
        let w = w.min(viewport.0 - x);
        let h = h.min(viewport.1 - y);
        if w == 0 || h == 0 {
            return;
        }
        pass.set_scissor_rect(x, y, w, h);
        self.pipeline
            .draw_range(pass, self.format, 0..self.instance_count);
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        const FRAME_INTERVAL_SECS: f64 = 1.0 / 60.0;
        if self.runtime.state.media.active() {
            return self
                .last_frame
                .checked_add(Duration::from_secs_f64(FRAME_INTERVAL_SECS));
        }
        if !self.animating || !self.runtime.animating() {
            return None;
        }
        let remaining = match self.runtime.wake_deadline() {
            Some(deadline) => {
                let remaining = deadline - self.runtime.clock();
                if !remaining.is_finite() {
                    return None;
                }
                remaining.max(0.0)
            }
            None => 0.0,
        };
        let wait = Duration::try_from_secs_f64(remaining.max(FRAME_INTERVAL_SECS)).ok()?;
        self.last_frame.checked_add(wait)
    }

    fn contains(placement: UiPlacement, x: f32, y: f32) -> bool {
        let [left, top, width, height] = placement.rect;
        let (left, top) = (left as f32, top as f32);
        x >= left && y >= top && x < left + width as f32 && y < top + height as f32
    }

    fn logical(placement: UiPlacement, x: f32, y: f32) -> (f32, f32) {
        let [left, top, ..] = placement.rect;
        (
            (x - left as f32) / placement.scale,
            (y - top as f32) / placement.scale,
        )
    }

    fn step_input(&mut self) {
        let was_animating = self.animating;
        self.runtime.frame(0.0);
        self.animating = self.runtime.animating();
        if !was_animating && self.animating {
            self.last_frame = Instant::now();
        }
        self.dirty = true;
    }

    pub(crate) fn pointer(&mut self, placement: UiPlacement, event: UiPointer) -> UiPointerResult {
        if !placement.valid() {
            return UiPointerResult::default();
        }
        match event {
            UiPointer::Leave => self.pointer_leave(),
            UiPointer::Cancel => self.pointer_cancel(),
            UiPointer::Move { x, y } => self.pointer_move(placement, x, y),
            UiPointer::Down { x, y } => self.pointer_down(placement, x, y, false),
            UiPointer::Up { x, y } => self.pointer_up(placement, x, y, false),
            UiPointer::Middle { x, y, down: true } => self.pointer_down(placement, x, y, true),
            UiPointer::Middle { x, y, down: false } => self.pointer_up(placement, x, y, true),
            UiPointer::Wheel { x, y, delta_y } => self.pointer_wheel(placement, x, y, delta_y),
        }
    }

    fn pointer_leave(&mut self) -> UiPointerResult {
        self.clear_pointer_capture()
    }

    fn pointer_cancel(&mut self) -> UiPointerResult {
        self.clear_pointer_capture()
    }

    fn clear_pointer_capture(&mut self) -> UiPointerResult {
        let captured = self.captured;
        let consumed = self.captured || self.hovering;
        self.captured = false;
        self.hovering = false;
        if consumed {
            if captured {
                self.runtime.cancel_pointer();
            } else {
                self.runtime.pointer_leave();
            }
            self.step_input();
        }
        let cursor = if consumed {
            self.runtime.cursor()
        } else {
            Cursor::Default
        };
        UiPointerResult { consumed, cursor }
    }

    fn pointer_move(&mut self, placement: UiPlacement, x: f32, y: f32) -> UiPointerResult {
        let inside = Self::contains(placement, x, y);
        if !inside && !self.captured {
            if self.hovering {
                self.hovering = false;
                self.runtime.pointer_leave();
                self.step_input();
            }
            return UiPointerResult::default();
        }
        self.hovering = inside;
        let (x, y) = Self::logical(placement, x, y);
        self.runtime.pointer_move(x, y);
        self.step_input();
        UiPointerResult {
            consumed: true,
            cursor: self.runtime.cursor(),
        }
    }

    fn pointer_down(
        &mut self,
        placement: UiPlacement,
        x: f32,
        y: f32,
        middle: bool,
    ) -> UiPointerResult {
        let inside = Self::contains(placement, x, y);
        if !inside && !self.captured {
            return UiPointerResult::default();
        }
        self.captured = true;
        self.hovering = inside;
        let (x, y) = Self::logical(placement, x, y);
        if middle {
            self.runtime.button_down(x, y, rune::PointerButton::Middle);
        } else {
            self.runtime.pointer_down(x, y);
        }
        self.step_input();
        UiPointerResult {
            consumed: true,
            cursor: self.runtime.cursor(),
        }
    }

    fn pointer_up(
        &mut self,
        placement: UiPlacement,
        x: f32,
        y: f32,
        middle: bool,
    ) -> UiPointerResult {
        let inside = Self::contains(placement, x, y);
        if !self.captured && !inside {
            return UiPointerResult::default();
        }
        let (x, y) = Self::logical(placement, x, y);
        if middle {
            self.runtime.button_up(x, y, rune::PointerButton::Middle);
        } else {
            self.runtime.pointer_up(x, y);
        }
        self.step_input();
        self.captured = false;
        self.hovering = inside;
        let cursor = if inside {
            self.runtime.cursor()
        } else {
            Cursor::Default
        };
        UiPointerResult {
            consumed: true,
            cursor,
        }
    }

    fn pointer_wheel(
        &mut self,
        placement: UiPlacement,
        x: f32,
        y: f32,
        delta_y: f32,
    ) -> UiPointerResult {
        let inside = Self::contains(placement, x, y);
        if !inside && !self.captured {
            return UiPointerResult::default();
        }
        let (x, y) = Self::logical(placement, x, y);
        self.runtime.wheel(x, y, delta_y / placement.scale);
        self.step_input();
        UiPointerResult {
            consumed: true,
            cursor: if inside {
                self.runtime.cursor()
            } else {
                Cursor::Default
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn upload_count(&self) -> u64 {
        self.uploads
    }

    #[cfg(test)]
    pub(crate) fn runtime(&self) -> &Runtime<UiState> {
        &self.runtime
    }
}

impl Renderer {
    /// Install or clear the layered UI's host state. The GPU layer is created on first use.
    pub fn set_ui(&mut self, state: Option<UiState>) {
        self.ui_layer = None;
        self.ui = state;
    }

    pub fn set_ui_reduced_motion(&mut self, reduced: bool) {
        if let Some(state) = &self.ui {
            state.media.set_reduced_motion(reduced);
        }
        if let Some(layer) = &mut self.ui_layer {
            layer.runtime.state.media.set_reduced_motion(reduced);
            layer.runtime.set_system_reduced_motion(reduced);
            layer.dirty = true;
        }
    }

    /// Show the UI layer at a physical rectangle, or hide it while retaining resources.
    pub fn place_ui(&mut self, placement: Option<UiPlacement>) {
        self.ui_placement = placement.filter(|placement| placement.valid());
        if self.ui_placement.is_none()
            && let Some(layer) = &mut self.ui_layer
        {
            let _ = layer.pointer_cancel();
        }
    }

    /// Run a host update against the UI state. Returns whether the state changed.
    pub fn update_ui(&mut self, f: impl FnOnce(&mut dyn Any, &mut Tx) -> bool) -> bool {
        self.ensure_ui_layer();
        self.ui_layer
            .as_deref_mut()
            .is_some_and(|layer| layer.update(f))
    }

    /// Forward one pointer input in physical client pixels.
    pub fn ui_pointer(&mut self, event: UiPointer) -> UiPointerResult {
        let Some(placement) = self.ui_placement else {
            return UiPointerResult::default();
        };
        if event
            .position()
            .is_some_and(|(x, y)| !UiLayer::contains(placement, x, y))
            && self.ui_layer.is_none()
        {
            return UiPointerResult::default();
        }
        if matches!(event, UiPointer::Leave) && self.ui_layer.is_none() {
            return UiPointerResult::default();
        }
        self.ensure_ui_layer();
        if self
            .ui_layer
            .as_deref()
            .is_some_and(|layer| !layer.uploaded)
        {
            self.prepare_ui_layer(Instant::now());
        }
        self.ui_layer
            .as_deref_mut()
            .map_or(UiPointerResult::default(), |layer| {
                layer.pointer(placement, event)
            })
    }

    /// Deadline of the next UI repaint while it animates; `None` at rest.
    pub fn ui_deadline(&self) -> Option<Instant> {
        self.ui_placement?;
        self.ui_layer.as_deref().and_then(|layer| layer.deadline())
    }

    fn ensure_ui_layer(&mut self) {
        if self.ui_layer.is_some() {
            return;
        }
        let Some(state) = self.ui.take() else {
            return;
        };
        self.ui_layer = Some(Box::new(UiLayer::new(
            &self.surface.device,
            &self.surface.queue,
            self.surface.format,
            state,
        )));
    }

    pub(crate) fn prepare_ui_layer(&mut self, now: Instant) {
        if self.ui_placement.is_none() {
            return;
        }
        self.ensure_ui_layer();
        if let (Some(layer), Some(placement)) = (self.ui_layer.as_deref_mut(), self.ui_placement) {
            layer.prepare(placement, self.size, now);
        }
    }

    pub(crate) fn draw_ui_layer(&self, pass: &mut rune_gpu::RenderPass<'_>) {
        if let (Some(layer), Some(placement)) = (self.ui_layer.as_deref(), self.ui_placement) {
            layer.draw(pass, placement, self.size);
        }
    }

    pub(crate) fn recover_ui_state(&mut self) {
        if let Some(layer) = self.ui_layer.take() {
            self.ui = Some(layer.into_state());
        }
    }

    #[cfg(test)]
    pub(crate) fn ui_layer(&self) -> Option<&UiLayer> {
        self.ui_layer.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layers::FrameOverlays,
        test_support::{cell_with_colors, fixture_frame},
    };
    use laztty_display::Frame;
    use rune::{Color, Spring, TextStyle, col, el, row, text};
    use std::{cell::Cell, sync::Arc};
    use windows::core::Result;

    const PAD: f32 = 6.0;
    const ROW_H: f32 = 10.0;
    const ROW_GAP: f32 = 1.0;
    const METER_H: f32 = 7.0;
    const UI_W: f32 = 160.0;
    const UI_H: f32 = 264.0;
    const SELECTED: usize = 3;
    const ORIGIN: (u32, u32) = (4, 5);
    const SELECTED_BGRA: [u8; 4] = [184, 126, 61, 255];

    #[expect(
        clippy::cast_sign_loss,
        reason = "test coordinates and DPI scales are non-negative"
    )]
    fn physical(points: f32, scale: f32) -> u32 {
        (points * scale).floor() as u32
    }

    struct ViewState {
        selected: usize,
        views: Rc<Cell<u32>>,
    }

    fn tab_view(state: &UiState, _: &mut Cx<UiState>) -> El {
        let host = state.host::<ViewState>();
        host.views.set(host.views.get() + 1);
        let style = TextStyle::new(8.0, 400.0).lh(ROW_H);
        let rows = (0..20).map(|index| {
            let selected = index == SELECTED;
            let fill = if selected {
                Color::srgb_u8(61, 126, 184)
            } else {
                Color::TRANSPARENT
            };
            row()
                .w_full()
                .h(ROW_H)
                .px(4.0)
                .radius(4.0)
                .fill(fill)
                .center_y()
                .child(
                    text(format!("tab {index} long title that should be elided"))
                        .font(style)
                        .color(if selected {
                            Color::WHITE
                        } else {
                            Color::srgb_u8(170, 180, 195)
                        })
                        .truncate(),
                )
        });
        let meters = (0..3).map(|index| {
            let (top, bottom) = [
                (Color::srgb_u8(40, 200, 120), Color::srgb_u8(220, 40, 80)),
                (Color::srgb_u8(60, 120, 230), Color::srgb_u8(230, 200, 60)),
                (Color::srgb_u8(200, 80, 220), Color::srgb_u8(40, 210, 220)),
            ][index];
            el().w_full().h(METER_H).radius(3.0).gradient(top, bottom)
        });
        col()
            .w(UI_W)
            .h(UI_H)
            .padding(PAD)
            .child(col().w_full().gap(ROW_GAP).children(rows))
            .child(col().w_full().mt(6.0).gap(3.0).children(meters))
    }

    fn blank_frame(cols: u16, rows: u16) -> Frame {
        let mut frame = fixture_frame();
        let cell = cell_with_colors("", frame.default_fg, frame.default_bg);
        frame.cols = cols;
        frame.rows = rows;
        frame.cells = Arc::new(vec![cell; usize::from(cols) * usize::from(rows)]);
        frame
    }

    fn new_renderer(width: u32, height: u32) -> Result<Renderer> {
        Renderer::new_offscreen(width, height, 96, 0.0, 12.0)
    }

    fn capture(renderer: &mut Renderer, frame: &Frame) -> Result<Vec<[u8; 4]>> {
        let (width, height) = renderer.size;
        let texture = renderer
            .surface
            .device
            .create_texture(&rune_gpu::TextureDescriptor {
                label: Some("ui layer readback"),
                size: rune_gpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: renderer.surface.format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = texture.create_view(&Default::default());
        renderer.render_with_cursors(frame, true, &view, None, FrameOverlays::default())?;
        crate::test_support::read_surface_texture(&renderer.surface, &texture)
    }

    fn at(pixels: &[[u8; 4]], width: u32, x: u32, y: u32) -> [u8; 4] {
        pixels[(y * width + x) as usize]
    }

    fn close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
        actual
            .into_iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(e) <= tolerance)
    }

    #[test]
    fn ui_layer_draws_tabs_and_meters_at_dpi_scales_with_and_without_cards() -> Result<()> {
        let (width, height) = (640, 560);
        let mut renderer = new_renderer(width, height)?;
        let frame = blank_frame(60, 20);
        for scale in [1.0_f32, 1.5, 2.0] {
            renderer.resize(width, height, physical(96.0, scale))?;
            let rect = [
                ORIGIN.0,
                ORIGIN.1,
                physical(UI_W, scale),
                physical(UI_H, scale),
            ];
            for cards in [false, true] {
                renderer.set_pane_cards(cards);
                renderer.set_ui(None);
                renderer.place_ui(None);
                let baseline = capture(&mut renderer, &frame)?;
                let views = Rc::new(Cell::new(0));
                renderer.set_ui(Some(UiState::new(
                    ViewState {
                        selected: SELECTED,
                        views: Rc::clone(&views),
                    },
                    tab_view,
                )));
                renderer.place_ui(Some(UiPlacement { rect, scale }));
                let pixels = capture(&mut renderer, &frame)?;
                assert!(views.get() >= 1, "the UI view must run");
                for y in 0..height {
                    for x in 0..width {
                        let inside = x >= rect[0]
                            && y >= rect[1]
                            && x < rect[0] + rect[2]
                            && y < rect[1] + rect[3];
                        if !inside {
                            assert_eq!(
                                at(&pixels, width, x, y),
                                at(&baseline, width, x, y),
                                "outside pixel ({x},{y}) changed at scale {scale}, cards {cards}"
                            );
                        }
                    }
                }
                let transparent = (
                    ORIGIN.0 + physical(1.0, scale),
                    ORIGIN.1 + physical(1.0, scale),
                );
                assert_eq!(
                    at(&pixels, width, transparent.0, transparent.1),
                    at(&baseline, width, transparent.0, transparent.1),
                    "transparent UI pixels keep the underlying alpha"
                );
                let selected = (
                    ORIGIN.0 + physical(PAD + 2.0, scale),
                    ORIGIN.1
                        + physical(
                            PAD + SELECTED as f32 * (ROW_H + ROW_GAP) + ROW_H / 2.0,
                            scale,
                        ),
                );
                assert!(
                    close(at(&pixels, width, selected.0, selected.1), SELECTED_BGRA, 1),
                    "selected row fill at scale {scale}, cards {cards}: {:?}",
                    at(&pixels, width, selected.0, selected.1)
                );
                let meter_x = ORIGIN.0 + physical(PAD + 40.0, scale);
                let meter_top = PAD + 20.0 * ROW_H + 19.0 * ROW_GAP + 6.0 + 1.0;
                let meter_bottom = meter_top + METER_H - 2.0;
                let top = at(
                    &pixels,
                    width,
                    meter_x,
                    ORIGIN.1 + physical(meter_top, scale),
                );
                let bottom = at(
                    &pixels,
                    width,
                    meter_x,
                    ORIGIN.1 + physical(meter_bottom, scale),
                );
                assert_eq!(top[3], 255);
                assert_eq!(bottom[3], 255);
                assert_ne!(top, bottom, "gradient meter must vary top to bottom");
            }
        }
        Ok(())
    }

    struct InputState {
        presses: Rc<Cell<u32>>,
    }

    fn input_view(_: &UiState, _: &mut Cx<UiState>) -> El {
        el().w(100.0).h(60.0).child(
            el().key("button")
                .absolute(10.0, 10.0)
                .size(80.0, 30.0)
                .fill(Color::srgb_u8(70, 110, 160))
                .cursor(Cursor::Pointer)
                .on_press(|state: &mut UiState| {
                    let presses = Rc::clone(&state.host::<InputState>().presses);
                    presses.set(presses.get() + 1);
                }),
        )
    }

    #[test]
    fn ui_pointer_delivers_one_press_and_releases_capture_outside() -> Result<()> {
        let mut renderer = new_renderer(400, 300)?;
        let presses = Rc::new(Cell::new(0));
        renderer.set_ui(Some(UiState::new(
            InputState {
                presses: Rc::clone(&presses),
            },
            input_view,
        )));
        let placement = UiPlacement {
            rect: [40, 30, 200, 120],
            scale: 2.0,
        };
        renderer.place_ui(Some(placement));
        renderer.prepare_ui_layer(Instant::now());
        let inside = (140.0, 80.0);
        let outside = (330.0, 250.0);
        let moved = renderer.ui_pointer(UiPointer::Move {
            x: inside.0,
            y: inside.1,
        });
        assert!(moved.consumed);
        assert_eq!(moved.cursor, Cursor::Pointer);
        assert!(
            !renderer
                .ui_pointer(UiPointer::Move {
                    x: outside.0,
                    y: outside.1,
                })
                .consumed
        );
        assert!(
            !renderer
                .ui_pointer(UiPointer::Down {
                    x: outside.0,
                    y: outside.1,
                })
                .consumed
        );
        assert!(
            !renderer
                .ui_pointer(UiPointer::Up {
                    x: outside.0,
                    y: outside.1,
                })
                .consumed
        );
        assert_eq!(presses.get(), 0);
        assert!(
            renderer
                .ui_pointer(UiPointer::Down {
                    x: inside.0,
                    y: inside.1,
                })
                .consumed
        );
        assert!(
            renderer
                .ui_pointer(UiPointer::Up {
                    x: inside.0,
                    y: inside.1,
                })
                .consumed
        );
        assert_eq!(presses.get(), 1, "on_press runs exactly once");
        assert!(
            renderer
                .ui_pointer(UiPointer::Down {
                    x: inside.0,
                    y: inside.1,
                })
                .consumed
        );
        let moved_out = renderer.ui_pointer(UiPointer::Move {
            x: outside.0,
            y: outside.1,
        });
        assert!(
            moved_out.consumed,
            "captured pointer moves still reach the UI"
        );
        let released = renderer.ui_pointer(UiPointer::Up {
            x: outside.0,
            y: outside.1,
        });
        assert!(released.consumed);
        assert_eq!(presses.get(), 1, "releasing outside must not press");
        assert!(!renderer.ui_layer().expect("UI layer").runtime().pressing());
        assert!(
            !renderer
                .ui_pointer(UiPointer::Move {
                    x: outside.0,
                    y: outside.1,
                })
                .consumed
        );
        assert!(
            renderer
                .ui_pointer(UiPointer::Wheel {
                    x: inside.0,
                    y: inside.1,
                    delta_y: 120.0,
                })
                .consumed
        );
        assert!(
            !renderer
                .ui_pointer(UiPointer::Wheel {
                    x: outside.0,
                    y: outside.1,
                    delta_y: 120.0,
                })
                .consumed
        );
        Ok(())
    }

    #[test]
    fn pointer_cancel_and_leave_release_capture() -> Result<()> {
        let mut renderer = new_renderer(400, 300)?;
        let presses = Rc::new(Cell::new(0));
        renderer.set_ui(Some(UiState::new(
            InputState {
                presses: Rc::clone(&presses),
            },
            input_view,
        )));
        renderer.place_ui(Some(UiPlacement {
            rect: [40, 30, 200, 120],
            scale: 2.0,
        }));
        renderer.prepare_ui_layer(Instant::now());
        let inside = (140.0, 80.0);
        let outside = (330.0, 250.0);
        for event in [UiPointer::Cancel, UiPointer::Leave] {
            assert!(
                renderer
                    .ui_pointer(UiPointer::Down {
                        x: inside.0,
                        y: inside.1
                    })
                    .consumed
            );
            assert!(
                renderer
                    .ui_pointer(UiPointer::Move {
                        x: outside.0,
                        y: outside.1
                    })
                    .consumed
            );
            assert!(renderer.ui_pointer(event).consumed);
            assert!(!renderer.ui_layer().expect("UI layer").runtime().pressing());
            assert!(
                !renderer
                    .ui_pointer(UiPointer::Move {
                        x: outside.0,
                        y: outside.1
                    })
                    .consumed
            );
            assert!(
                !renderer
                    .ui_pointer(UiPointer::Up {
                        x: outside.0,
                        y: outside.1
                    })
                    .consumed
            );
        }
        assert_eq!(presses.get(), 0);
        Ok(())
    }

    #[test]
    fn unchanged_frames_do_not_rebuild_upload_or_schedule() -> Result<()> {
        let mut renderer = new_renderer(400, 300)?;
        let views = Rc::new(Cell::new(0));
        renderer.set_ui(Some(UiState::new(
            ViewState {
                selected: SELECTED,
                views: Rc::clone(&views),
            },
            tab_view,
        )));
        renderer.place_ui(Some(UiPlacement {
            rect: [4, 5, 160, 264],
            scale: 1.0,
        }));
        let start = Instant::now();
        renderer.prepare_ui_layer(start);
        let layer = renderer.ui_layer().expect("UI layer");
        assert_eq!(views.get(), 1);
        assert_eq!(layer.upload_count(), 1);
        assert!(renderer.ui_deadline().is_none());
        renderer.prepare_ui_layer(start + Duration::from_millis(16));
        let layer = renderer.ui_layer().expect("UI layer");
        assert_eq!(views.get(), 1, "unchanged frame must not rebuild the view");
        assert_eq!(
            layer.upload_count(),
            1,
            "unchanged frame must not re-upload"
        );
        assert!(renderer.ui_deadline().is_none());
        assert!(renderer.update_ui(|host, _| {
            let state = host.downcast_mut::<ViewState>().expect("view state");
            state.selected = 4;
            true
        }));
        renderer.prepare_ui_layer(start + Duration::from_millis(32));
        let layer = renderer.ui_layer().expect("UI layer");
        assert_eq!(views.get(), 2);
        assert_eq!(layer.upload_count(), 2);
        renderer.prepare_ui_layer(start + Duration::from_millis(48));
        let layer = renderer.ui_layer().expect("UI layer");
        assert_eq!(views.get(), 2);
        assert_eq!(layer.upload_count(), 2);
        assert!(renderer.ui_deadline().is_none());
        renderer.recover_ui_state();
        assert!(renderer.ui_layer().is_none());
        renderer.prepare_ui_layer(start + Duration::from_millis(64));
        let layer = renderer.ui_layer().expect("recreated UI layer");
        assert_eq!(views.get(), 3);
        assert_eq!(layer.upload_count(), 1);
        assert!(renderer.ui_deadline().is_none());
        Ok(())
    }

    #[test]
    fn unused_ui_creates_no_rune_runtime() -> Result<()> {
        let before = created_runtimes();
        let mut renderer = new_renderer(320, 240)?;
        let frame = blank_frame(40, 20);
        let _ = capture(&mut renderer, &frame)?;
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, 120, 200],
            scale: 1.0,
        }));
        let _ = capture(&mut renderer, &frame)?;
        assert_eq!(
            created_runtimes(),
            before,
            "a window without UI state must not create a Rune UI runtime"
        );
        Ok(())
    }
    fn hover_view(_: &UiState, _: &mut Cx<UiState>) -> El {
        let motion = Spring::new(0.2, 0.0);
        el().w(100.0)
            .h(60.0)
            .fill(Color::srgb_u8(20, 30, 40))
            .hover(Color::srgb_u8(120, 160, 220))
            .hover_motion(motion, motion)
    }

    fn animated_renderer(start: Instant) -> Result<Renderer> {
        let mut renderer = new_renderer(200, 120)?;
        renderer.set_ui(Some(UiState::new((), hover_view)));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, 200, 120],
            scale: 1.0,
        }));
        renderer.prepare_ui_layer(start);
        assert!(
            renderer
                .ui_pointer(UiPointer::Move { x: 10.0, y: 10.0 })
                .consumed
        );
        renderer.prepare_ui_layer(start + Duration::from_millis(16));
        Ok(renderer)
    }

    #[test]
    fn input_starting_from_rest_does_not_advance_a_full_frame() -> Result<()> {
        let mut renderer = new_renderer(200, 120)?;
        renderer.set_ui(Some(UiState::new((), hover_view)));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, 200, 120],
            scale: 1.0,
        }));
        let idle_start = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("clock supports one second");
        renderer.prepare_ui_layer(idle_start);
        assert!(renderer.ui_deadline().is_none());
        assert!(
            renderer
                .ui_pointer(UiPointer::Move { x: 10.0, y: 10.0 })
                .consumed
        );
        let first_frame = Instant::now() + Duration::from_millis(16);
        renderer.prepare_ui_layer(first_frame);
        let clock = renderer.ui_layer().expect("UI layer").runtime().clock();
        assert!(
            clock < 0.1,
            "the first frame after idling must not advance by the 250 ms cap: {clock}"
        );
        assert!(
            renderer.ui_deadline().is_some(),
            "the hover transition must not finish on its first frame after idling"
        );
        Ok(())
    }

    #[test]
    fn ui_deadline_is_stable_while_the_frame_clock_does_not_advance() -> Result<()> {
        let start = Instant::now();
        let renderer = animated_renderer(start)?;
        let first = renderer.ui_deadline().expect("hover transition animating");
        let second = renderer.ui_deadline().expect("hover transition animating");
        assert_eq!(first, second, "deadline must be anchored to the last frame");
        Ok(())
    }

    #[test]
    fn hover_transition_settles_in_finite_frames_and_clears_deadline() -> Result<()> {
        let start = Instant::now();
        let mut renderer = animated_renderer(start)?;
        assert!(renderer.ui_deadline().is_some());
        let mut now = start;
        let mut frames = 0;
        loop {
            now += Duration::from_millis(16);
            renderer.prepare_ui_layer(now);
            frames += 1;
            if renderer.ui_deadline().is_none() {
                break;
            }
            assert!(frames < 240, "hover transition did not settle");
        }
        assert!(frames > 0, "hover transition actually advanced");
        assert!(renderer.ui_deadline().is_none());
        Ok(())
    }
}
