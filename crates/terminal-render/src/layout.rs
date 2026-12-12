//! Renderer layout metrics, sidebar/chrome placement, and style configuration.

use crate::{
    ChromeCells, ChromeLayer, ChromePlacement, ChromeShape, GridPlacement, PaneFocus, Renderer,
    pane_cards::CardStyle,
};
#[cfg(all(test, feature = "gpu-audit"))]
use laztty_core::Cell;
use laztty_core::Rgb;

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
