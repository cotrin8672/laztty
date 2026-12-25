mod clipboard;
mod copy;
#[cfg(test)]
mod graphics_conformance;
mod history;
mod hold;
mod images;
mod input;
mod orzma;
mod placements;
#[cfg(test)]
mod reference_tests;
mod render;
mod rows;
mod search_capture;
mod selection;
#[cfg(test)]
mod tests;
mod viewport;
pub use viewport::{SelectionGesture, SelectionHit};

pub(crate) use history::TextHistory;
pub(crate) use hold::SYNCHRONIZED_OUTPUT_MODE;
pub(crate) use laztty_ghostty::{NativeEvent, SemanticPrompt};
pub(crate) use rows::RowCommand;
pub(crate) use search_capture::SearchCapture;

use crate::InlineTicket;
use crate::{CursorShape, Scroll, Size, frame::ConfiguredColors};
use anyhow::Result;
use laztty_ghostty::Terminal as NativeTerminal;
use laztty_ghostty::{GridPoint, GridSpace, Pin, SelectionRange};
use placements::Anchor;
#[cfg(test)]
use placements::MAX_PLACEMENTS;
use std::collections::{HashMap, HashSet};

pub(crate) struct Terminal {
    apc_payload_len: Option<usize>,
    apc_tickets: HashSet<InlineTicket>,
    apc_virtuals: HashMap<InlineTicket, bool>,
    apc_v2: Option<orzma::OfflineApc>,
    awaiting_v2: Option<Vec<u8>>,
    apc_events: Vec<NativeEvent>,
    cell_size: (u32, u32),
    next_mount_seq: u64,
    /// Ordered by the most recent successful mount of each instance.
    anchors: Vec<Anchor>,
    hold: Option<hold::HeldFrame>,
    mouse_selection: Option<selection::MouseSelection>,
    selection_contents: Option<Vec<u8>>,
    copy: Option<copy::CopyMode>,
    kitty_apc: search_capture::KittyApcPrefix,
    attached_viewports: viewport::AttachedViewports,
    #[cfg(test)]
    pub(crate) fail_next_clipboard_begin: bool,
    // Drop the tracked pins before their native terminal.
    native: NativeTerminal,
}

impl Terminal {
    /// Read the native terminal without bypassing pane policy on writes.
    pub(crate) fn native(&self) -> &NativeTerminal {
        &self.native
    }

    pub(crate) fn new(size: Size) -> Result<Self> {
        let mut terminal = Self {
            apc_payload_len: None,
            apc_tickets: HashSet::new(),
            apc_virtuals: HashMap::new(),
            apc_v2: None,
            awaiting_v2: None,
            apc_events: Vec::new(),
            cell_size: (1, 1),
            next_mount_seq: 0,
            anchors: Vec::new(),
            hold: None,
            mouse_selection: None,
            selection_contents: None,
            copy: None,
            kitty_apc: Default::default(),
            attached_viewports: Default::default(),
            #[cfg(test)]
            fail_next_clipboard_begin: false,
            native: NativeTerminal::new(size.cols, size.rows)?,
        };
        terminal.set_colors(&Default::default());
        terminal.set_default_cursor(CursorShape::Block, true);
        Ok(terminal)
    }

    #[cfg(windows)]
    pub(crate) fn set_text_sizing(&mut self, enabled: bool) {
        self.native.set_text_sizing(enabled);
    }

    fn used_text_sizing(&self) -> bool {
        self.native.used_text_sizing()
    }

    pub(crate) fn set_terminal_settings(
        &mut self,
        settings: &laztty_terminal_api::TerminalSettings,
    ) -> Result<()> {
        self.native.set_terminal_settings(settings)
    }

    pub(crate) fn set_kitty_graphics_options(
        &mut self,
        options: crate::KittyGraphicsOptions,
    ) -> Result<()> {
        self.native.set_kitty_graphics_options(options)
    }

    pub(crate) fn set_colors(&mut self, colors: &ConfiguredColors) {
        let palette: [_; 256] = std::array::from_fn(|i| colors.palette(i));
        self.native.set_colors(
            &palette,
            colors.foreground(),
            colors.background(),
            colors.cursor,
        );
    }

    pub(crate) fn set_default_cursor(&mut self, shape: CursorShape, blinking: bool) {
        self.native.set_default_cursor(shape, blinking);
    }

    pub(crate) fn write(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.kitty_apc.observe(data);
        let might_write_selection = self.selection_intersects_active();
        self.write_vt(data);
        self.invalidate_changed_selection(might_write_selection);
    }

    pub(crate) fn write_screen_change(&mut self, data: &[u8]) {
        // Reconcile under the old scrolling region, then observe the new
        // screen or margins before later input can change them again.
        let (final_byte, prefix) = data
            .split_last()
            .expect("screen change includes its final byte");
        self.write(prefix);
        self.write(std::slice::from_ref(final_byte));
    }

    pub(crate) fn at_ground(&self) -> bool {
        self.native.at_ground()
    }

    fn vt_write(&mut self, data: &[u8]) {
        self.native.write(data);
    }

    fn pin_at(&self, space: GridSpace, col: u16, row: u32) -> Result<Pin> {
        self.native.pin_at(space, col, row)
    }

    pub(crate) fn scroll_offset(&self) -> usize {
        let scrollbar = self.native.scrollbar();
        scrollbar
            .total
            .saturating_sub(scrollbar.offset + scrollbar.len) as usize
    }

    pub(crate) fn max_scroll_offset(&self) -> usize {
        self.native.history_rows() as usize
    }

    pub(crate) fn scroll(&mut self, action: Scroll) {
        self.native.scroll(action);
    }

    pub(crate) fn resize(&mut self, size: Size) -> Result<()> {
        let shorter = size.rows < self.native.rows();
        let previous_anchors = self.anchors.len();
        self.native.resize(size.cols, size.rows)?;
        self.reconcile_attached_viewports_after_resize();
        self.observe_hold(None);
        self.reconcile_anchors_after_resize(size, shorter);
        self.sync_evicted_apc_anchors(previous_anchors);
        self.refresh_selection_contents();
        Ok(())
    }

    pub(crate) fn clear_scrollback(&mut self) {
        if !self.native.alternate() {
            let previous_anchors = self.anchors.len();
            let selection = self.selected_history();
            self.native.clear_scrollback();
            self.reset_attached_history();
            self.invalidate_purged_selection(selection);
            self.reconcile();
            self.sync_evicted_apc_anchors(previous_anchors);
        }
    }

    // Explicit native grid operations bypass the APC-aware VT write.
    // A hidden but still pinned view keeps its route; an evicted one does not.
    fn sync_evicted_apc_anchors(&mut self, previous: usize) {
        if self.anchors.len() < previous {
            self.update_apc_anchors(false);
        }
    }

    pub(crate) fn write_scrollback_erase(&mut self, data: &[u8]) {
        let (last, prefix) = data
            .split_last()
            .expect("erase command includes its final byte");
        self.write(prefix);
        let selection = self.selected_history();
        self.write(std::slice::from_ref(last));
        if !self.native.alternate() && self.native.history_rows() == 0 {
            self.reset_attached_history();
        }
        self.invalidate_purged_selection(selection);
    }
}
