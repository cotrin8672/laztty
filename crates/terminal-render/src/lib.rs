//! Rune terminal grids presented through a premultiplied DX12 composition surface.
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
mod layers;
mod layout;
#[cfg(test)]
mod ligature_gpu;
mod ligatures;
#[cfg(all(test, feature = "gpu-audit"))]
mod native_text;
mod paint;
mod pane_cards;
mod rune_font;
mod rune_grid;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(all(test, feature = "gpu-audit"))]
mod trial;
mod ui_layer;
mod ui_media;
pub use ui_media::UiMedia;

pub use chrome_shapes::ChromeShape;
pub use cursor_animation::CursorAnimation;
pub use gpu_surface::{CompositionOverlay, WebViewLayer};
pub use images::PaneImage;
pub use layers::{
    ChromeCells, ChromeLayer, ChromePlacement, DEFAULT_PANE_FOCUS_GLOW, PaneBackground, PaneFade,
    PaneFocus, PositionedBackground, PositionedDivider, PositionedPane, ScrolledPane, SplitLayers,
};
pub use laztty_geometry::GridPlacement;
pub use paint::PaintRequest;
/// Rune primitives for TypeScript sidebar host nodes.
pub use rune as ui;
pub use rune::{Color, Cursor as UiCursor, El, Spring, TextStyle};
pub use rune::{col, text};
pub use ui_layer::{UiPlacement, UiPointer, UiPointerResult, UiState};

use background::WindowBackground;
use chrome_shapes::ShapePipeline;
use cursor_animation::Motion;
use gpu_surface::GpuSurface;
use images::ImageRenderer;
use layers::{ChromeSlot, FrameOverlays};
use laztty_display::Rgb;
use pane_cards::PaneCards;
use rune_font::RuneFont;
use rune_grid::RuneGrid;
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::Result,
};

pub struct Renderer {
    // Rune owns sizeable inline caches. Keep them off the Windows GUI thread stack.
    body: Box<RuneGrid>,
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
    sidebar_cols: u16,
    sidebar_open: bool,
    chrome_overlay: u32,
    chrome: [ChromeSlot; 3],
    chrome_shapes: Option<ShapePipeline>,
    pane_focus: Option<PaneFocus>,
    cursor_motion: Motion,
    ui: Option<UiState>,
    ui_layer: Option<Box<ui_layer::UiLayer>>,
    ui_placement: Option<UiPlacement>,
    #[cfg(all(test, feature = "gpu-audit"))]
    last_texture: Option<rune_gpu::Texture>,
}

impl Renderer {
    pub fn adapter_info(&self) -> Result<String> {
        self.surface.adapter_info()
    }

    /// Create a windowless WARP renderer for offscreen captures and examples.
    pub fn new_offscreen(
        width: u32,
        height: u32,
        dpi: u32,
        opacity: f32,
        font_points: f32,
    ) -> Result<Self> {
        let surface = GpuSurface::headless_warp(width, height)?;
        Self::from_surface(surface, (width, height), dpi, opacity, None, font_points)
    }

    /// Render one frame to RGBA pixels without presenting to a window.
    pub fn render_rgba(&mut self, frame: &laztty_display::Frame) -> Result<Vec<u8>> {
        let (width, height) = self.size;
        let texture = self
            .surface
            .device
            .create_texture(&rune_gpu::TextureDescriptor {
                label: Some("laztty offscreen frame"),
                size: rune_gpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: self.surface.format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = texture.create_view(&Default::default());
        self.render_with_cursors(frame, true, &view, None, FrameOverlays::default())?;
        self.read_bgra(&texture, width, height)
    }

    fn read_bgra(&self, texture: &rune_gpu::Texture, width: u32, height: u32) -> Result<Vec<u8>> {
        use windows::Win32::Foundation::E_FAIL;
        use windows::core::Error;
        let padded = (width * 4).next_multiple_of(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self
            .surface
            .device
            .create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("laztty offscreen readback"),
                size: u64::from(padded) * u64::from(height),
                usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
        let mut encoder = self
            .surface
            .device
            .create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            rune_gpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        self.surface.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(rune_gpu::MapMode::Read, move |mapped| {
                let _ = tx.send(mapped);
            });
        self.surface
            .device
            .poll(rune_gpu::PollType::wait_indefinitely())
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        rx.recv()
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        let mapped = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        let swap = self.surface.format == rune_gpu::TextureFormat::Bgra8Unorm;
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for row in mapped.chunks_exact(padded as usize) {
            for pixel in row[..width as usize * 4].as_chunks::<4>().0 {
                if swap {
                    out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
                } else {
                    out.extend_from_slice(pixel);
                }
            }
        }
        drop(mapped);
        buffer.unmap();
        Ok(out)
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

    /// Return false when the window must submit a full frame for recovery.
    pub fn try_commit_overlay(&self) -> bool {
        self.surface.can_commit_overlay() && self.commit_composition().is_ok()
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
        let size = (
            u32::try_from(client.right.max(1)).unwrap_or(u32::MAX),
            u32::try_from(client.bottom.max(1)).unwrap_or(u32::MAX),
        );
        let surface = GpuSurface::new(hwnd, size.0, size.1)?;
        Self::from_surface(surface, size, dpi, opacity, font_family, font_points)
    }

    pub(crate) fn from_surface(
        surface: GpuSurface,
        size: (u32, u32),
        dpi: u32,
        opacity: f32,
        font_family: Option<&str>,
        font_points: f32,
    ) -> Result<Self> {
        let glyphs = RuneFont::new(dpi, font_family, font_points, false)?;
        let body = Box::new(RuneGrid::new(
            &surface.device,
            &surface.queue,
            surface.format,
        ));
        Ok(Self {
            body,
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
            sidebar_cols: 0,
            sidebar_open: false,
            chrome_overlay: 0,
            chrome: Default::default(),
            chrome_shapes: None,
            pane_focus: None,
            cursor_motion: Motion::default(),
            ui: None,
            ui_layer: None,
            ui_placement: None,
            #[cfg(all(test, feature = "gpu-audit"))]
            last_texture: None,
        })
    }
}

fn ready<T>(future: std::future::Ready<T>) -> T {
    future.into_inner()
}
