//! Public layer, pane, split, and chrome types passed into the renderer.

use crate::{
    GridPlacement,
    chrome_shapes::{ChromeShape, ShapeBuffer},
    images::PaneImage,
    rune_grid::RuneGrid,
};
use laztty_display::{Cell, Cursor, Frame, Rgb};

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
    pub(crate) fn placement(&self, body: GridPlacement, cell_size: (u32, u32)) -> GridPlacement {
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

impl SplitLayers<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.panes.is_empty()
            && self.backgrounds.is_empty()
            && self.dividers.is_empty()
            && self.fading.is_none()
    }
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

pub(crate) type ChromeShapeUploadKey = ((i32, i32), (u32, u32), [u32; 4]);

#[derive(Default)]
pub(crate) struct ChromeSlot {
    pub(crate) cells: Option<ChromeCells>,
    pub(crate) shapes: Vec<ChromeShape>,
    pub(crate) placement: Option<ChromePlacement>,
    pub(crate) grid: Option<Box<RuneGrid>>,
    pub(crate) shape_buffer: ShapeBuffer,
    /// Origin and viewport of the uploaded cell instances.
    pub(crate) prepared: Option<((i32, i32), (u32, u32))>,
    /// Origin, viewport, and pass backdrop RGBA bits of the uploaded shape instances.
    pub(crate) shapes_prepared: Option<ChromeShapeUploadKey>,
}

#[derive(Default)]
pub(crate) struct FrameOverlays<'a> {
    pub(crate) inactive: &'a [(Cursor, Rgb)],
    pub(crate) scrolled: &'a [ScrolledPane],
    pub(crate) images: &'a [PaneImage],
    pub(crate) cursor_position: Option<[f32; 2]>,
    pub(crate) cursor_trail: Option<crate::cursor_animation::Trail>,
    pub(crate) extra_positions: &'a [[f32; 2]],
    pub(crate) split: SplitLayers<'a>,
}
