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

use background::WindowBackground;
use chrome_shapes::ShapePipeline;
use cursor_animation::Motion;
use gpu_surface::GpuSurface;
use images::ImageRenderer;
use layers::{ChromeSlot, FrameOverlays};
use laztty_display::{Cell, Rgb};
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
    last_texture: Option<rune_gpu::Texture>,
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
        let size = (
            u32::try_from(client.right.max(1)).unwrap_or(u32::MAX),
            u32::try_from(client.bottom.max(1)).unwrap_or(u32::MAX),
        );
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
}

fn run_blocking<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll};
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}
