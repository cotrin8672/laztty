//! Rune terminal grids presented through a premultiplied wgpu composition surface.
#![cfg(windows)]

#[cfg(all(test, feature = "gpu-audit"))]
mod audit;
mod background;
mod chrome_shapes;
mod composition_surface;
mod cursor_animation;
mod frame_render;
mod gpu_buffer;
mod gpu_surface;
mod images;
#[cfg(test)]
mod ligature_gpu;
mod ligatures;
#[cfg(all(test, feature = "gpu-audit"))]
mod native_text;
mod pane_cards;
mod rune_font;
mod rune_grid;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(all(test, feature = "gpu-audit"))]
mod trial;

use background::WindowBackground;
pub use chrome_shapes::ChromeShape;
use chrome_shapes::{ShapeBuffer, ShapePipeline};
pub use cursor_animation::CursorAnimation;
use cursor_animation::{Motion, Target};
pub use gpu_surface::CompositionOverlay;
use gpu_surface::GpuSurface;
use images::ImageRenderer;
pub use images::PaneImage;
use laztty_core::{Cell, Cursor, Frame, Rgb};
pub use laztty_geometry::GridPlacement;
use pane_cards::{CardStyle, PaneCards};

use rune_font::RuneFont;
use rune_grid::RuneGrid;
use std::time::Instant;
use windows::{
    Win32::{
        Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT},
        Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET},
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::Result,
};

pub const DEFAULT_PANE_FOCUS_GLOW: Rgb = Rgb {
    r: 142,
    g: 219,
    b: 180,
};

/// Body-grid focus metadata; footer rendering remains independent.
#[derive(Clone, PartialEq, Eq)]
pub struct PaneFocus {
    /// Active cell rectangle: x, y, width, height.
    pub active: [u16; 4],
    /// Sorted row-major cell indices whose divider colors remain unchanged.
    pub dividers: Vec<usize>,
    /// Default colors of the visible panes, positioned in the stitched grid.
    pub backgrounds: Vec<PaneBackground>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PaneBackground {
    pub rect: [u16; 4],
    pub color: Rgb,
}

/// Cells of a moving pane, with the preceding history row prepended.
pub struct ScrolledPane {
    pub rect: [u16; 4],
    pub offset: u32,
    pub active: bool,
    /// Set when the caret is pinned to the viewport as the rows move beneath it.
    pub cursor_position: Option<[f32; 2]>,
    pub frame: Frame,
}

impl ScrolledPane {
    fn placement(&self, body: GridPlacement, cell_size: (u32, u32)) -> GridPlacement {
        let [x, y, _, _] = self.rect;
        let mut grid = body.at_cell((x, y), cell_size);
        grid.origin.1 += self.offset as i32 - cell_size.1 as i32;
        grid
    }
}

/// A split pane (or divider) drawn at a client-pixel origin and clipped to its displayed area.
pub struct PositionedPane {
    pub origin: (i32, i32),
    pub clip: [u32; 4],
    pub active: bool,
    pub frame: Frame,
}

pub struct PositionedBackground {
    pub clip: [u32; 4],
    pub color: Rgb,
    pub active: bool,
}

pub struct PositionedDivider {
    pub origin: (i32, i32),
    pub clip: [u32; 4],
    pub vertical: bool,
    pub color: Rgb,
}

#[derive(Clone, Copy)]
pub struct PaneFade {
    pub pane: u64,
    pub clip: [u32; 4],
    pub opacity: f32,
}

#[derive(Clone, Copy, Default)]
pub struct SplitLayers<'a> {
    pub panes: &'a [PositionedPane],
    pub backgrounds: &'a [PositionedBackground],
    pub dividers: &'a [PositionedDivider],
    pub fading: Option<PaneFade>,
}

/// Row-major cells drawn over the window backdrop, outside the pane cards.
#[derive(Clone, PartialEq)]
pub struct ChromeCells {
    pub cols: u16,
    pub rows: u16,
    /// Pixel offset of the cell grid from the layer's placement origin.
    pub offset: (i32, i32),
    /// Vertical step between rows in pixels. Zero uses the cell height.
    pub row_stride: u32,
    pub cells: Vec<Cell>,
}

/// Retained chrome layers. Each keeps its grid and glyph atlas while hidden.
#[derive(Clone, Copy)]
pub enum ChromeLayer {
    Sidebar = 0,
    TitleBar = 1,
    TitleButtons = 2,
}

/// Where a chrome layer appears this frame: its origin and a hard clip
/// (x, y, width, height) in client pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ChromePlacement {
    pub origin: (i32, i32),
    pub clip: [u32; 4],
}

type ChromeShapeUploadKey = ((i32, i32), (u32, u32), [u32; 4]);

#[derive(Default)]
struct ChromeSlot {
    cells: Option<ChromeCells>,
    shapes: Vec<ChromeShape>,
    placement: Option<ChromePlacement>,
    grid: Option<Box<RuneGrid>>,
    shape_buffer: ShapeBuffer,
    /// Origin and viewport of the uploaded cell instances.
    prepared: Option<((i32, i32), (u32, u32))>,
    /// Origin, viewport, and pass backdrop RGBA bits of the uploaded shape instances.
    shapes_prepared: Option<ChromeShapeUploadKey>,
}

/// Columns the terminal keeps before the sidebar narrows, and the narrowest sidebar shown.
const SIDEBAR_MIN_TERMINAL_COLS: u32 = 40;
const SIDEBAR_MIN_COLS: u32 = 8;

#[derive(Default)]
struct FrameOverlays<'a> {
    inactive: &'a [(Cursor, Rgb)],
    scrolled: &'a [ScrolledPane],
    images: &'a [PaneImage],
    cursor_position: Option<[f32; 2]>,
    extra_positions: &'a [[f32; 2]],
    split: SplitLayers<'a>,
}

pub struct Renderer {
    // Rune owns sizeable inline caches. Keep them off the Windows GUI thread stack.
    body: Box<RuneGrid>,
    footer: Option<Box<RuneGrid>>,
    scrolled: Vec<RuneGrid>,
    scrolled_before_split: Option<usize>,
    images: Option<Box<ImageRenderer>>,
    fading_image_pane: Option<u64>,
    background: WindowBackground,
    cards: Option<Box<PaneCards>>,
    pane_cards_enabled: bool,
    pane_focus_glow: Rgb,
    surface: GpuSurface,
    glyphs: RuneFont,
    size: (u32, u32),
    font_family: Option<String>,
    font_points: f32,
    opacity: f32,
    status_line: Option<Vec<Cell>>,
    sidebar_cols: u16,
    chrome_overlay: u32,
    chrome: [ChromeSlot; 3],
    chrome_shapes: Option<ShapePipeline>,
    fullscreen_layout: bool,
    pane_focus: Option<PaneFocus>,
    cursor_motion: Motion,
    #[cfg(all(test, feature = "gpu-audit"))]
    last_texture: Option<wgpu::Texture>,
}

impl Renderer {
    pub fn adapter_info(&self) -> Result<String> {
        self.surface.adapter_info()
    }

    /// Attach a visual on the window thread. Drop it before the renderer.
    pub fn add_composition_overlay(&self) -> Result<CompositionOverlay> {
        self.surface.add_composition_overlay()
    }

    /// Attach a socket WebView between default backgrounds and terminal cells.
    pub fn add_terminal_webview(&mut self) -> Result<CompositionOverlay> {
        self.with_device_recovery(|renderer| renderer.surface.add_terminal_webview())
    }

    /// Submit pending composition edits together on the window thread.
    pub fn commit_composition(&self) -> Result<()> {
        self.surface.commit_composition()
    }

    /// Whether a visual edit still awaits a submitted composition frame.
    pub fn composition_pending(&self) -> bool {
        self.surface.composition_pending()
    }

    /// # Safety
    /// The HWND must remain live on this thread for the lifetime of the renderer.
    pub unsafe fn new(
        hwnd: isize,
        dpi: u32,
        opacity: f32,
        font_family: Option<&str>,
        font_points: f32,
    ) -> Result<Self> {
        let hwnd = HWND(hwnd as _);
        let mut client = RECT::default();
        // SAFETY: Caller guarantees `hwnd` is a valid live window handle; `client` is a valid out-pointer.
        unsafe { GetClientRect(hwnd, &mut client)? };
        let size = (client.right.max(1) as u32, client.bottom.max(1) as u32);
        let surface = GpuSurface::new(hwnd, size.0, size.1)?;
        let glyphs = RuneFont::new(dpi, font_family, font_points, false)?;
        let body = Box::new(RuneGrid::new(
            &surface.device,
            &surface.queue,
            surface.format,
        ));
        Ok(Self {
            body,
            footer: None,
            scrolled: Vec::new(),
            scrolled_before_split: None,
            images: None,
            fading_image_pane: None,
            background: WindowBackground::default(),
            cards: None,
            pane_cards_enabled: false,
            pane_focus_glow: DEFAULT_PANE_FOCUS_GLOW,
            surface,
            glyphs,
            size,
            font_family: font_family.map(str::to_owned),
            font_points,
            opacity: opacity.clamp(0., 1.),
            status_line: None,
            sidebar_cols: 0,
            chrome_overlay: 0,
            chrome: Default::default(),
            chrome_shapes: None,
            fullscreen_layout: false,
            pane_focus: None,
            cursor_motion: Motion::default(),
            #[cfg(all(test, feature = "gpu-audit"))]
            last_texture: None,
        })
    }
    pub fn cell_size(&self) -> (u32, u32) {
        self.glyphs.cell_size()
    }

    pub fn set_pane_cards(&mut self, enabled: bool) {
        self.pane_cards_enabled = enabled;
        if !enabled {
            self.cards = None;
        }
    }

    pub fn set_background_opacity(&mut self, opacity: f32) {
        debug_assert!((0.0..=1.0).contains(&opacity));
        self.opacity = opacity;
    }

    pub fn set_pane_focus_glow(&mut self, color: Rgb) {
        self.pane_focus_glow = color;
    }

    pub fn card_inset(&self) -> u32 {
        if self.pane_cards_enabled {
            CardStyle::pixels(14, self.glyphs.dpi())
        } else {
            0
        }
    }

    pub fn set_pane_focus(&mut self, focus: Option<PaneFocus>) {
        self.pane_focus = focus;
    }

    #[cfg(all(test, feature = "gpu-audit"))]
    pub fn show_status_line(&mut self, visible: bool) {
        if visible {
            self.status_line.get_or_insert_with(Vec::new);
        } else {
            self.status_line = None;
        }
    }

    #[cfg(all(test, feature = "gpu-audit"))]
    pub fn status_cells(&mut self) -> Option<&mut Vec<Cell>> {
        self.status_line.as_mut()
    }

    /// Widest tab sidebar, in cells.
    pub fn set_sidebar_columns(&mut self, cols: u16) {
        self.sidebar_cols = cols;
    }

    /// Sidebar width in cells as configured or last resized.
    pub fn sidebar_columns(&self) -> u16 {
        self.sidebar_cols
    }

    /// Widen or narrow the displayed sidebar by `delta` columns.
    pub fn adjust_sidebar(&mut self, delta: i32, client_width: u32) -> bool {
        let shown = match self.sidebar_columns_for(client_width) {
            0 => self.sidebar_cols,
            cols => cols,
        };
        self.resize_sidebar(i32::from(shown) + delta, client_width)
    }

    /// Resize the sidebar to `cols`, within what `client_width` allows, and
    /// report whether the displayed width changed.
    pub fn resize_sidebar(&mut self, cols: i32, client_width: u32) -> bool {
        let before = self.sidebar_columns_for(client_width);
        let total = client_width.saturating_sub(3 * self.card_inset()) / self.cell_size().0.max(1);
        self.sidebar_cols = clamp_sidebar_columns(cols, total);
        self.sidebar_columns_for(client_width) != before
    }

    /// Sidebar cells for a client width. The sidebar narrows before the
    /// terminal drops below a usable width, then disappears.
    pub fn sidebar_columns_for(&self, client_width: u32) -> u16 {
        let cw = self.cell_size().0.max(1);
        let total = client_width.saturating_sub(3 * self.card_inset()) / cw;
        let cols =
            u32::from(self.sidebar_cols).min(total.saturating_sub(SIDEBAR_MIN_TERMINAL_COLS));
        if cols < SIDEBAR_MIN_COLS {
            0
        } else {
            cols as u16
        }
    }

    /// Pixels left of the terminal cards taken by the sidebar and its inset.
    pub fn sidebar_width_for(&self, client_width: u32) -> u32 {
        match self.sidebar_columns_for(client_width) {
            0 => 0,
            cols => u32::from(cols) * self.cell_size().0 + self.card_inset(),
        }
    }

    pub fn sidebar_width(&self) -> u32 {
        self.sidebar_width_for(self.size.0)
    }

    /// Height of the foreground top-edge chrome overlay band, in client pixels.
    /// Underlying terminal, card, split, and sidebar geometry stays fixed.
    pub fn set_chrome_overlay(&mut self, pixels: u32) {
        self.chrome_overlay = pixels;
    }

    pub fn chrome_overlay(&self) -> u32 {
        self.chrome_overlay
    }

    /// Top clip of the pane-card aperture below the foreground chrome overlay,
    /// in client pixels. Zero when the overlay is hidden.
    pub fn chrome_aperture_top(&self) -> u32 {
        if self.chrome_overlay == 0 {
            return 0;
        }
        let gutter = if self.pane_cards_enabled {
            self.card_inset()
                .saturating_sub(CardStyle::margin(self.glyphs.dpi()))
        } else {
            0
        };
        self.chrome_overlay.saturating_add(gutter)
    }

    /// Replace a layer's cells. Call only when they change; the next frame
    /// lays them out and uploads them once.
    pub fn set_chrome_cells(&mut self, layer: ChromeLayer, cells: ChromeCells) {
        let slot = &mut self.chrome[layer as usize];
        if slot.cells.as_ref() != Some(&cells) {
            slot.cells = Some(cells);
            slot.prepared = None;
        }
    }

    /// Replace a layer's vector shapes. Call only when they change; the next
    /// frame uploads them once.
    pub fn set_chrome_shapes(&mut self, layer: ChromeLayer, shapes: Vec<ChromeShape>) {
        let slot = &mut self.chrome[layer as usize];
        if slot.shapes != shapes {
            slot.shapes = shapes;
            slot.shapes_prepared = None;
        }
    }

    /// Show a layer at a placement, or hide it while keeping its resources.
    /// A new origin re-uploads the instances; a new clip only changes the draw.
    pub fn place_chrome(&mut self, layer: ChromeLayer, placement: Option<ChromePlacement>) {
        self.chrome[layer as usize].placement = placement;
    }

    /// Columns the footer row paints, through the final partial column.
    pub fn footer_columns(&self) -> u16 {
        self.size
            .0
            .div_ceil(self.cell_size().0.max(1))
            .min(u32::from(u16::MAX)) as u16
    }

    pub fn set_fullscreen_layout(&mut self, fullscreen: bool) {
        self.fullscreen_layout = fullscreen;
    }

    pub fn content_top(&self) -> u32 {
        if self.status_line.is_some() && !self.fullscreen_layout {
            self.glyphs.dpi().div_ceil(96)
        } else {
            0
        }
    }

    pub fn reserved_height(&self) -> u32 {
        if self.status_line.is_some() {
            self.content_top() + self.cell_size().1
        } else {
            0
        }
    }

    pub fn initial_client_height(&self, rows: u16) -> u32 {
        // The restored profile window starts with a 12-DIP gap. A partial
        // cell there becomes usable when a resize or zoom makes it fit.
        let cell_height = self.cell_size().1;
        let gap = if self.status_line.is_some() {
            ((12 * self.glyphs.dpi() + 48) / 96).min(cell_height.saturating_sub(1))
        } else {
            0
        };
        u32::from(rows) * cell_height + self.reserved_height() + gap
    }

    fn clear_glyph_caches(&mut self) {
        self.body.clear_cache();
        if let Some(footer) = &mut self.footer {
            footer.clear_cache();
        }
        for pane in &mut self.scrolled {
            pane.clear_cache();
        }
        for slot in &mut self.chrome {
            if let Some(grid) = &mut slot.grid {
                grid.clear_cache();
            }
            slot.prepared = None;
        }
    }

    pub fn set_synthetic_bold(&mut self, enabled: bool) {
        if self.glyphs.synthetic_bold() != enabled {
            self.glyphs.set_synthetic_bold(enabled);
            self.clear_glyph_caches();
        }
    }

    pub fn reconfigure(
        &mut self,
        dpi: u32,
        opacity: f32,
        family: Option<&str>,
        points: f32,
    ) -> Result<()> {
        if !points.is_finite() || points <= 0. || !(0.0..=1.0).contains(&opacity) {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        if dpi != self.glyphs.dpi()
            || family != self.font_family.as_deref()
            || points != self.font_points
        {
            self.glyphs = RuneFont::new(dpi, family, points, self.glyphs.synthetic_bold())?;
            self.font_family = family.map(str::to_owned);
            self.font_points = points;
            self.clear_glyph_caches();
        }
        self.opacity = opacity;
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<()> {
        if dpi != self.glyphs.dpi() {
            self.glyphs = RuneFont::new(
                dpi,
                self.font_family.as_deref(),
                self.font_points,
                self.glyphs.synthetic_bold(),
            )?;
            self.clear_glyph_caches();
        }
        let size = (width, height);
        if self.size != size {
            self.with_device_recovery(|renderer| renderer.surface.resize(width, height))?;
            self.size = size;
        }
        Ok(())
    }

    pub fn paint(&mut self, frame: &Frame) -> Result<()> {
        self.paint_with_cursor_focus(frame, true)
    }

    pub fn paint_with_cursor_focus(&mut self, frame: &Frame, focused: bool) -> Result<()> {
        self.paint_with_inactive_cursors(frame, focused, &[])
    }

    /// Inactive pane cursors are steady outlines in the same cell grid and GPU batch.
    pub fn paint_with_inactive_cursors(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
    ) -> Result<()> {
        self.paint_with_scroll(frame, focused, inactive, &[])
            .map(|_| ())
    }

    pub fn paint_with_scroll(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
    ) -> Result<bool> {
        self.paint_with_scroll_and_images(frame, focused, inactive, scrolled, &[])
    }

    /// Render graphics in each pane's native back-to-front order within each layer.
    /// The pane clips are disjoint.
    pub fn paint_with_scroll_and_images(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
    ) -> Result<bool> {
        self.paint_with_animated_cursor(frame, focused, inactive, scrolled, images, None)
    }

    pub fn paint_with_split(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
        split: SplitLayers<'_>,
    ) -> Result<bool> {
        self.reset_cursor_animation();
        self.with_device_recovery(|renderer| {
            renderer.present_frame(
                frame,
                focused,
                FrameOverlays {
                    inactive,
                    scrolled,
                    images,
                    cursor_position: None,
                    extra_positions: &[],
                    split,
                },
            )
        })
    }

    pub fn cursor_animation_deadline(&self) -> Option<Instant> {
        self.cursor_motion.deadline
    }

    pub fn cursor_animation_due(&mut self, now: Instant) -> bool {
        let deadline = &mut self.cursor_motion.deadline;
        if deadline.is_some_and(|at| at <= now) {
            *deadline = None;
            true
        } else {
            false
        }
    }

    pub fn reset_cursor_animation(&mut self) {
        self.cursor_motion = Motion::default();
    }

    /// Paint the active cursor at a pixel position while the logical caret advances immediately.
    pub fn paint_with_animated_cursor(
        &mut self,
        frame: &Frame,
        focused: bool,
        inactive: &[(Cursor, Rgb)],
        scrolled: &[ScrolledPane],
        images: &[PaneImage],
        animation: Option<CursorAnimation>,
    ) -> Result<bool> {
        let now = Instant::now();
        let animation = animation.filter(|_| focused);
        let motion = animation.as_ref().and_then(|animation| {
            let pane = self
                .pane_focus
                .as_ref()
                .map_or([0, 0, frame.cols, frame.rows], |focus| focus.active);
            let placement = self.grid_placement();
            let cells = self.cell_size();
            let (frame, placement) = scrolled
                .iter()
                .find(|scrolled| scrolled.active)
                .map_or((frame, placement), |scrolled| {
                    (&scrolled.frame, scrolled.placement(placement, cells))
                });
            let target = Target::new(animation, frame, pane, placement, cells)?;
            Some(
                self.cursor_motion
                    .sample(target, now, animation.frame_interval),
            )
        });
        let cursor_position = motion.as_ref().and_then(Motion::position);
        let extra_positions = motion
            .as_ref()
            .and_then(Motion::extra_positions)
            .unwrap_or(&[]);
        let presented = self.with_device_recovery(|renderer| {
            renderer.present_frame(
                frame,
                focused,
                FrameOverlays {
                    inactive,
                    scrolled,
                    images,
                    cursor_position,
                    extra_positions,
                    split: SplitLayers::default(),
                },
            )
        })?;
        if presented {
            self.cursor_motion = motion.unwrap_or_default();
        } else if let Some(animation) = animation.as_ref().filter(|_| motion.is_some()) {
            self.cursor_motion
                .retry_present(now, animation.frame_interval);
        } else {
            self.reset_cursor_animation();
        }
        Ok(presented)
    }

    /// Release cached image textures when a pane is removed.
    pub fn forget_pane_images(&mut self, pane_id: u64) {
        if let Some(images) = &mut self.images {
            images.forget_pane(pane_id);
        }
    }

    fn with_device_recovery<T>(
        &mut self,
        mut operation: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<T> {
        match operation(self) {
            Err(error) if Self::device_lost(&error) => {
                self.rebuild()?;
                operation(self)
            }
            result => result,
        }
    }

    fn device_lost(error: &windows::core::Error) -> bool {
        matches!(
            error.code(),
            DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | D2DERR_RECREATE_TARGET
        )
    }

    fn rebuild(&mut self) -> Result<()> {
        self.background = WindowBackground::default();
        self.images = None;
        self.cards = None;
        self.surface.rebuild()?;
        *self.body = RuneGrid::new(
            &self.surface.device,
            &self.surface.queue,
            self.surface.format,
        );
        self.footer = None;
        self.scrolled.clear();
        self.chrome_shapes = None;
        for slot in &mut self.chrome {
            slot.grid = None;
            slot.shape_buffer = ShapeBuffer::default();
            slot.prepared = None;
            slot.shapes_prepared = None;
        }
        self.scrolled_before_split = None;
        Ok(())
    }

    pub fn grid_placement(&self) -> GridPlacement {
        let inset = self.card_inset();
        GridPlacement {
            viewport: self.size,
            origin: (
                (self.sidebar_width() + inset) as i32,
                (self.content_top() + inset) as i32,
            ),
        }
    }
}

/// A resized sidebar keeps the minimum width and leaves a usable terminal.
/// When the window cannot fit both, it takes the minimum and is then hidden.
fn clamp_sidebar_columns(cols: i32, total_cols: u32) -> u16 {
    let widest = total_cols
        .saturating_sub(SIDEBAR_MIN_TERMINAL_COLS)
        .max(SIDEBAR_MIN_COLS);
    cols.clamp(SIDEBAR_MIN_COLS as i32, widest as i32) as u16
}

#[cfg(test)]
mod sidebar_tests {
    use super::clamp_sidebar_columns;

    #[test]
    fn resized_sidebar_keeps_its_minimum_and_a_usable_terminal() {
        assert_eq!(clamp_sidebar_columns(-3, 120), 8);
        assert_eq!(clamp_sidebar_columns(30, 120), 30);
        assert_eq!(clamp_sidebar_columns(100, 120), 80);
        assert_eq!(clamp_sidebar_columns(20, 30), 8);
    }
}
