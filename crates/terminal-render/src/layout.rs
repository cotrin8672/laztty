//! Renderer layout metrics, sidebar/chrome placement, and style configuration.

use crate::{
    ChromeCells, ChromeLayer, ChromePlacement, ChromeShape, GridPlacement, PaneFocus, Renderer,
    pane_cards::CardStyle,
};
use laztty_display::Rgb;

/// Columns the terminal keeps before the sidebar narrows, and the narrowest sidebar shown.
const SIDEBAR_MIN_TERMINAL_COLS: u32 = 40;
const SIDEBAR_MIN_COLS: u32 = 8;

impl Renderer {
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

    /// Widest tab sidebar, in cells.
    pub fn set_sidebar_columns(&mut self, cols: u16) {
        self.sidebar_cols = cols;
        self.sidebar_open = cols != 0;
    }

    /// Requested visibility, independent of automatic hiding in narrow windows.
    pub fn sidebar_open(&self) -> bool {
        self.sidebar_open
    }

    /// Keep the resized width for the next time the sidebar opens.
    pub fn set_sidebar_open(&mut self, open: bool) -> bool {
        if self.sidebar_cols == 0 || self.sidebar_open == open {
            return false;
        }
        self.sidebar_open = open;
        true
    }

    /// Widen or narrow the displayed sidebar by `delta` columns.
    pub fn adjust_sidebar(&mut self, delta: i32, client_width: u32) -> bool {
        if !self.sidebar_open {
            return false;
        }
        let shown = match self.sidebar_columns_for(client_width) {
            0 => self.sidebar_cols,
            cols => cols,
        };
        self.resize_sidebar(i32::from(shown) + delta, client_width)
    }

    /// Resize the sidebar to `cols`, within what `client_width` allows, and
    /// report whether the displayed width changed.
    pub fn resize_sidebar(&mut self, cols: i32, client_width: u32) -> bool {
        if !self.sidebar_open {
            return false;
        }
        let before = self.sidebar_columns_for(client_width);
        let total = client_width.saturating_sub(3 * self.card_inset()) / self.cell_size().0.max(1);
        self.sidebar_cols = clamp_sidebar_columns(cols, total);
        self.sidebar_columns_for(client_width) != before
    }

    /// Sidebar cells for a client width. A configured sidebar keeps its minimum
    /// width until the window can no longer hold both it and the terminal.
    pub fn sidebar_columns_for(&self, client_width: u32) -> u16 {
        let configured = u32::from(self.sidebar_cols);
        if !self.sidebar_open {
            return 0;
        }
        let cw = self.cell_size().0.max(1);
        let total = client_width.saturating_sub(3 * self.card_inset()) / cw;
        let widest = total.saturating_sub(SIDEBAR_MIN_TERMINAL_COLS);
        if widest < SIDEBAR_MIN_COLS {
            0
        } else {
            configured.clamp(SIDEBAR_MIN_COLS, widest) as u16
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

    pub fn grid_placement(&self) -> GridPlacement {
        let inset = self.card_inset();
        GridPlacement {
            viewport: self.size,
            origin: ((self.sidebar_width() + inset) as i32, inset as i32),
        }
    }
}

/// A resized sidebar keeps the minimum width and leaves a usable terminal.
/// When the window cannot fit both, it takes the minimum and is then hidden.
fn clamp_sidebar_columns(cols: i32, total_cols: u32) -> u16 {
    let widest = total_cols
        .saturating_sub(SIDEBAR_MIN_TERMINAL_COLS)
        .max(SIDEBAR_MIN_COLS);
    u16::try_from(cols.clamp(SIDEBAR_MIN_COLS as i32, widest as i32)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod sidebar_tests {
    use super::{Renderer, clamp_sidebar_columns};

    #[test]
    fn resized_sidebar_keeps_its_minimum_and_a_usable_terminal() {
        assert_eq!(clamp_sidebar_columns(-3, 120), 8);
        assert_eq!(clamp_sidebar_columns(30, 120), 30);
        assert_eq!(clamp_sidebar_columns(100, 120), 80);
        assert_eq!(clamp_sidebar_columns(20, 30), 8);
    }

    #[test]
    fn sidebar_visibility_preserves_resized_width_in_narrow_windows() {
        let mut renderer = Renderer::new_offscreen(800, 600, 96, 1.0, 11.0).unwrap();
        renderer.set_sidebar_columns(18);
        assert!(renderer.adjust_sidebar(2, 1600));
        assert_eq!(renderer.sidebar_columns_for(100), 0);
        assert!(renderer.sidebar_open());
        assert!(renderer.set_sidebar_open(false));
        assert!(!renderer.set_sidebar_open(false));
        assert_eq!(renderer.sidebar_width_for(1600), 0);
        assert!(!renderer.adjust_sidebar(4, 1600));
        assert!(renderer.set_sidebar_open(true));
        assert!(!renderer.set_sidebar_open(true));
        assert_eq!(renderer.sidebar_columns_for(1600), 20);
        assert!(renderer.set_sidebar_open(false));
        renderer.set_sidebar_columns(18);
        assert_eq!(renderer.sidebar_columns_for(1600), 18);
    }

    #[test]
    fn sidebar_disabled_reports_zero_and_ignores_resizing() {
        let mut renderer = Renderer::new_offscreen(800, 600, 96, 1.0, 11.0).unwrap();
        renderer.set_sidebar_columns(0);
        assert!(!renderer.set_sidebar_open(true));
        assert_eq!(renderer.sidebar_columns_for(1600), 0);
        assert_eq!(renderer.sidebar_width_for(1600), 0);
        assert!(!renderer.adjust_sidebar(4, 1600));
        assert!(!renderer.resize_sidebar(30, 1600));
        assert_eq!(renderer.sidebar_columns_for(1600), 0);
    }
}
