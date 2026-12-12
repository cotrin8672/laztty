use crate::palette::CommandPalette;

/// Local modal UI state (`CommandPalette`, scrollback `HistorySearch`, and Vim-style copy mode).
#[derive(Default)]
pub(super) struct ModalOverlay {
    command_palette: Option<CommandPalette>,
    search: Option<laztty_core::HistorySearch>,
    copy_mode: bool,
    copy_exit_key: Option<u16>,
}

impl ModalOverlay {
    /// True when any local modal UI intercepts terminal keyboard/file-drop/WebView input.
    pub(super) fn is_active(&self) -> bool {
        self.copy_mode || self.search.is_some() || self.command_palette.is_some()
    }

    /// True when an overlay disables smooth scroll-phase overscan and link hover on the active pane.
    pub(super) fn blocks_scroll_phase(&self) -> bool {
        self.search.is_some() || self.command_palette.is_some()
    }

    /// True when mouse wheel ticks scroll the active pane directly instead of passing through.
    pub(super) fn scrolls_on_wheel(&self) -> bool {
        self.search.is_some() || self.copy_mode
    }

    pub(super) fn is_copy_mode(&self) -> bool {
        self.copy_mode
    }

    pub(super) fn enter_copy_mode(&mut self) {
        self.copy_mode = true;
    }

    pub(super) fn exit_copy_mode(&mut self, exit_vk: u16) {
        self.copy_mode = false;
        self.copy_exit_key = Some(exit_vk);
    }

    /// Suppresses key-repeat events for the key that just exited copy mode; clears on a fresh press.
    pub(super) fn consume_copy_exit_repeat(&mut self, vk: u16, repeat: bool) -> bool {
        if !repeat {
            self.copy_exit_key = None;
            false
        } else {
            self.copy_exit_key == Some(vk)
        }
    }

    pub(super) fn open_search(&mut self, search: laztty_core::HistorySearch) {
        self.search = Some(search);
    }

    pub(super) fn search(&self) -> Option<&laztty_core::HistorySearch> {
        self.search.as_ref()
    }

    pub(super) fn search_mut(&mut self) -> Option<&mut laztty_core::HistorySearch> {
        self.search.as_mut()
    }

    pub(super) fn take_search(&mut self) -> Option<laztty_core::HistorySearch> {
        self.search.take()
    }

    pub(super) fn has_active_search_query(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| !search.query().is_empty())
    }

    pub(super) fn open_palette(&mut self, palette: CommandPalette) {
        self.command_palette = Some(palette);
    }

    pub(super) fn palette(&self) -> Option<&CommandPalette> {
        self.command_palette.as_ref()
    }

    pub(super) fn palette_mut(&mut self) -> Option<&mut CommandPalette> {
        self.command_palette.as_mut()
    }

    pub(super) fn close_palette(&mut self) {
        self.command_palette = None;
    }

    /// Extracts pane-scoped modal state before switching the active pane.
    pub(super) fn prepare_pane_switch(&mut self) -> (Option<laztty_core::HistorySearch>, bool) {
        (self.search.take(), self.copy_mode)
    }

    /// Resets pane-scoped modal state after switching the active pane.
    pub(super) fn finish_pane_switch(&mut self) {
        self.search = None;
        self.copy_mode = false;
        self.copy_exit_key = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::KeyMap;

    #[test]
    fn copy_mode_exit_key_suppresses_only_matching_repeats() {
        let mut overlay = ModalOverlay::default();
        assert!(!overlay.is_active());
        assert!(!overlay.is_copy_mode());

        overlay.enter_copy_mode();
        assert!(overlay.is_active());
        assert!(overlay.is_copy_mode());
        assert!(overlay.scrolls_on_wheel());
        assert!(!overlay.blocks_scroll_phase());

        overlay.exit_copy_mode(0x51);
        assert!(!overlay.is_active());
        assert!(!overlay.is_copy_mode());
        assert!(overlay.consume_copy_exit_repeat(0x51, true));
        assert!(!overlay.consume_copy_exit_repeat(0x52, true));
        // A non-repeat key press clears the latched exit key.
        assert!(!overlay.consume_copy_exit_repeat(0x51, false));
        assert!(!overlay.consume_copy_exit_repeat(0x51, true));
    }

    #[test]
    fn command_palette_lifecycle_and_pane_switch_isolation() {
        let mut overlay = ModalOverlay::default();
        overlay.open_palette(CommandPalette::new(&KeyMap::default()));
        assert!(overlay.is_active());
        assert!(overlay.blocks_scroll_phase());
        assert!(!overlay.scrolls_on_wheel());
        assert!(overlay.palette().is_some());

        // Switching panes clears pane-scoped modes without dismissing the command palette.
        overlay.enter_copy_mode();
        let (search, was_copy_mode) = overlay.prepare_pane_switch();
        assert!(search.is_none());
        assert!(was_copy_mode);
        overlay.finish_pane_switch();
        assert!(!overlay.is_copy_mode());
        assert!(overlay.palette().is_some());

        overlay.close_palette();
        assert!(!overlay.is_active());
        assert!(!overlay.blocks_scroll_phase());
    }
}
