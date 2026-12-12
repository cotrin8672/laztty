use crate::palette::CommandPalette;

/// Mutually exclusive active local modal UI mode.
#[derive(Default)]
enum ActiveModal {
    #[default]
    None,
    CommandPalette(CommandPalette),
    Search(laztty_core::HistorySearch),
    CopyMode,
}

/// Local modal UI state (`CommandPalette`, scrollback `HistorySearch`, and Vim-style copy mode).
#[derive(Default)]
pub(super) struct ModalOverlay {
    active: ActiveModal,
    copy_exit_key: Option<u16>,
}

impl ModalOverlay {
    /// True when any local modal UI intercepts terminal keyboard/file-drop/WebView input.
    pub(super) fn is_active(&self) -> bool {
        !matches!(self.active, ActiveModal::None)
    }

    /// True when an overlay disables smooth scroll-phase overscan and link hover on the active pane.
    pub(super) fn blocks_scroll_phase(&self) -> bool {
        matches!(
            self.active,
            ActiveModal::Search(_) | ActiveModal::CommandPalette(_)
        )
    }

    /// True when mouse wheel ticks scroll the active pane directly instead of passing through.
    pub(super) fn scrolls_on_wheel(&self) -> bool {
        matches!(self.active, ActiveModal::Search(_) | ActiveModal::CopyMode)
    }

    pub(super) fn is_copy_mode(&self) -> bool {
        matches!(self.active, ActiveModal::CopyMode)
    }

    pub(super) fn enter_copy_mode(&mut self) {
        self.active = ActiveModal::CopyMode;
    }

    pub(super) fn exit_copy_mode(&mut self, exit_vk: u16) {
        if matches!(self.active, ActiveModal::CopyMode) {
            self.active = ActiveModal::None;
        }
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
        self.active = ActiveModal::Search(search);
    }

    pub(super) fn search(&self) -> Option<&laztty_core::HistorySearch> {
        match &self.active {
            ActiveModal::Search(search) => Some(search),
            _ => None,
        }
    }

    pub(super) fn search_mut(&mut self) -> Option<&mut laztty_core::HistorySearch> {
        match &mut self.active {
            ActiveModal::Search(search) => Some(search),
            _ => None,
        }
    }

    pub(super) fn take_search(&mut self) -> Option<laztty_core::HistorySearch> {
        if !matches!(self.active, ActiveModal::Search(_)) {
            return None;
        }
        match std::mem::take(&mut self.active) {
            ActiveModal::Search(search) => Some(search),
            _ => None,
        }
    }

    pub(super) fn has_active_search_query(&self) -> bool {
        self.search()
            .is_some_and(|search| !search.query().is_empty())
    }

    pub(super) fn open_palette(&mut self, palette: CommandPalette) {
        self.active = ActiveModal::CommandPalette(palette);
    }

    pub(super) fn palette(&self) -> Option<&CommandPalette> {
        match &self.active {
            ActiveModal::CommandPalette(palette) => Some(palette),
            _ => None,
        }
    }

    pub(super) fn palette_mut(&mut self) -> Option<&mut CommandPalette> {
        match &mut self.active {
            ActiveModal::CommandPalette(palette) => Some(palette),
            _ => None,
        }
    }

    pub(super) fn close_palette(&mut self) {
        if matches!(self.active, ActiveModal::CommandPalette(_)) {
            self.active = ActiveModal::None;
        }
    }

    /// Extracts pane-scoped modal state before switching the active pane.
    pub(super) fn prepare_pane_switch(&mut self) -> (Option<laztty_core::HistorySearch>, bool) {
        let copy_mode = self.is_copy_mode();
        let search = self.take_search();
        (search, copy_mode)
    }

    /// Resets pane-scoped modal state after switching the active pane, keeping window-scoped palette open.
    pub(super) fn finish_pane_switch(&mut self) {
        if matches!(self.active, ActiveModal::Search(_) | ActiveModal::CopyMode) {
            self.active = ActiveModal::None;
        }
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
    fn modes_are_mutually_exclusive_and_pane_switch_preserves_palette() {
        let mut overlay = ModalOverlay::default();
        overlay.open_palette(CommandPalette::new(&KeyMap::default()));
        assert!(overlay.is_active());
        assert!(overlay.blocks_scroll_phase());
        assert!(!overlay.scrolls_on_wheel());
        assert!(overlay.palette().is_some());

        // Switching panes while the palette is open keeps the palette intact.
        let (search, was_copy_mode) = overlay.prepare_pane_switch();
        assert!(search.is_none());
        assert!(!was_copy_mode);
        overlay.finish_pane_switch();
        assert!(overlay.palette().is_some());

        // Entering copy mode replaces the palette exclusively.
        overlay.enter_copy_mode();
        assert!(overlay.is_copy_mode());
        assert!(overlay.palette().is_none());

        // Switching panes clears pane-scoped copy mode.
        let (search, was_copy_mode) = overlay.prepare_pane_switch();
        assert!(search.is_none());
        assert!(was_copy_mode);
        overlay.finish_pane_switch();
        assert!(!overlay.is_active());
        assert!(!overlay.is_copy_mode());

        // Opening and closing palette returns to inactive.
        overlay.open_palette(CommandPalette::new(&KeyMap::default()));
        overlay.close_palette();
        assert!(!overlay.is_active());
        assert!(!overlay.blocks_scroll_phase());
    }
}
