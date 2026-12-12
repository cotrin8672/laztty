use super::dividers::SplitDrag;
use crate::input_state::Clicks;
use laztty_core::{Modifiers, MouseButton, MousePixels, SelectionKind};
use laztty_session::PaneId;
use windows_sys::Win32::Foundation::POINT;

/// A button reported to the application, with the pane that received the
/// press and the last position reported to it.
#[derive(Clone, Copy)]
pub(super) struct AppButton {
    pub(super) pane: PaneId,
    pub(super) button: MouseButton,
    pub(super) col: u16,
    pub(super) row: u16,
    pub(super) mods: Modifiers,
    pub(super) pixels: MousePixels,
}

/// Edge transition when updating selection auto-scroll speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DragScrollTransition {
    Unchanged,
    Started,
    Stopped,
    Updated,
}

/// Pointer hover, link tracking, multi-click, and active drag/capture state for `Host`.
pub(super) struct PointerCapture {
    clicks: Clicks,
    drag_point: POINT,
    drag_scroll: i32,
    dragging: bool,
    split_drag: Option<SplitDrag>,
    sidebar_drag: Option<i64>,
    hover_pane: Option<PaneId>,
    hover_cell: Option<(u16, i32)>,
    link_cursor: bool,
    pressed_link: Option<String>,
    pointer_position: Option<POINT>,
    pointer_inside: bool,
    app_button: Option<AppButton>,
}

impl Default for PointerCapture {
    fn default() -> Self {
        Self {
            clicks: Clicks::default(),
            drag_point: POINT { x: 0, y: 0 },
            drag_scroll: 0,
            dragging: false,
            split_drag: None,
            sidebar_drag: None,
            hover_pane: None,
            hover_cell: None,
            link_cursor: false,
            pressed_link: None,
            pointer_position: None,
            pointer_inside: false,
            app_button: None,
        }
    }
}

impl PointerCapture {
    pub(super) fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// True while a terminal selection drag or application mouse button capture owns the pointer.
    pub(super) fn has_terminal_gesture(&self) -> bool {
        self.dragging || self.app_button.is_some()
    }

    /// True while a terminal gesture or split divider drag blocks title bar / wheel chrome handling.
    pub(super) fn blocks_chrome(&self) -> bool {
        self.dragging || self.app_button.is_some() || self.split_drag.is_some()
    }

    pub(super) fn position(&self) -> Option<POINT> {
        self.pointer_position
    }

    pub(super) fn inside_position(&self) -> Option<POINT> {
        self.pointer_position.filter(|_| self.pointer_inside)
    }

    pub(super) fn is_inside(&self) -> bool {
        self.pointer_inside
    }

    pub(super) fn on_cursor_moved(&mut self, point: POINT) {
        self.pointer_position = Some(point);
        self.pointer_inside = true;
    }

    /// Records that the pointer left the client area, clearing hover state and returning
    /// the previously hovered pane along with whether the link cursor was active.
    pub(super) fn on_cursor_left(&mut self) -> (Option<PaneId>, bool) {
        self.pointer_inside = false;
        let pane = self.hover_pane.take();
        self.hover_cell = None;
        (pane, self.link_cursor)
    }

    pub(super) fn has_hover(&self) -> bool {
        self.hover_cell.is_some()
    }

    pub(super) fn hover_pane(&self) -> Option<PaneId> {
        self.hover_pane
    }

    pub(super) fn hover_cell(&self) -> Option<(u16, i32)> {
        self.hover_cell
    }

    pub(super) fn hovered_in_pane(&self, pane: PaneId) -> Option<(u16, i32)> {
        (self.hover_pane == Some(pane))
            .then_some(self.hover_cell)
            .flatten()
    }

    pub(super) fn hovered_other_pane(&self, active: PaneId) -> Option<(PaneId, (u16, i32))> {
        self.hover_pane
            .filter(|&id| id != active)
            .zip(self.hover_cell)
    }

    pub(super) fn set_hover(&mut self, pane: Option<PaneId>, cell: Option<(u16, i32)>) -> bool {
        let changed = self.hover_pane != pane || self.hover_cell != cell;
        self.hover_pane = pane;
        self.hover_cell = cell;
        changed
    }

    /// Clears hover pane and cell, returning whether a hovered cell was previously present.
    pub(super) fn clear_hover(&mut self) -> bool {
        self.hover_pane = None;
        self.hover_cell.take().is_some()
    }

    pub(super) fn clear_hover_for_webview(&mut self) {
        self.hover_cell = None;
        self.hover_pane = None;
        self.link_cursor = false;
    }

    pub(super) fn reset_for_pane_switch(&mut self) {
        self.hover_cell = None;
        self.hover_pane = None;
        self.pressed_link = None;
        self.link_cursor = false;
    }

    pub(super) fn link_cursor(&self) -> bool {
        self.link_cursor
    }

    pub(super) fn update_link_cursor(&mut self, active: bool) -> bool {
        if self.link_cursor == active {
            return false;
        }
        self.link_cursor = active;
        true
    }

    pub(super) fn set_pressed_link(&mut self, target: Option<String>) {
        self.pressed_link = target;
    }

    pub(super) fn clear_pressed_link(&mut self) {
        self.pressed_link = None;
    }

    pub(super) fn take_pressed_link(&mut self) -> Option<String> {
        self.pressed_link.take()
    }

    pub(super) fn click_selection_kind(&mut self, x: i32, y: i32) -> SelectionKind {
        self.clicks.at(x, y)
    }

    pub(super) fn drag_point(&self) -> POINT {
        self.drag_point
    }

    pub(super) fn set_drag_point(&mut self, point: POINT) {
        self.drag_point = point;
    }

    pub(super) fn drag_scroll(&self) -> i32 {
        self.drag_scroll
    }

    pub(super) fn start_selection_drag(&mut self, point: POINT) {
        self.dragging = true;
        self.drag_point = point;
    }

    pub(super) fn finish_selection_drag(&mut self) -> DragScrollTransition {
        self.dragging = false;
        self.set_drag_scroll(0)
    }

    pub(super) fn set_drag_scroll(&mut self, amount: i32) -> DragScrollTransition {
        if self.drag_scroll == amount {
            return DragScrollTransition::Unchanged;
        }
        let transition = if amount == 0 {
            DragScrollTransition::Stopped
        } else if self.drag_scroll == 0 {
            DragScrollTransition::Started
        } else {
            DragScrollTransition::Updated
        };
        self.drag_scroll = amount;
        transition
    }

    pub(super) fn split_drag(&self) -> Option<SplitDrag> {
        self.split_drag
    }

    pub(super) fn start_split_drag(&mut self, split: SplitDrag) {
        self.split_drag = Some(split);
    }

    pub(super) fn finish_split_drag(&mut self) {
        self.split_drag = None;
    }

    pub(super) fn sidebar_drag(&self) -> Option<i64> {
        self.sidebar_drag
    }

    pub(super) fn start_sidebar_drag(&mut self, grab: i64) {
        self.sidebar_drag = Some(grab);
    }

    pub(super) fn finish_sidebar_drag(&mut self) {
        self.sidebar_drag = None;
    }

    pub(super) fn press_app_button(&mut self, held: AppButton) {
        self.app_button = Some(held);
    }

    pub(super) fn matches_app_button(&self, button: MouseButton) -> bool {
        self.app_button.is_some_and(|held| held.button == button)
    }

    pub(super) fn held_app_button(&self) -> Option<MouseButton> {
        self.app_button.map(|held| held.button)
    }

    pub(super) fn update_app_button_position(&mut self, col: u16, row: u16, pixels: MousePixels) {
        if let Some(held) = &mut self.app_button {
            (held.col, held.row, held.pixels) = (col, row, pixels);
        }
    }

    pub(super) fn take_app_button(&mut self) -> Option<AppButton> {
        self.app_button.take()
    }

    /// Cancels all active pointer/drag captures and returns the resulting drag-scroll transition.
    pub(super) fn cancel_active_capture(&mut self) -> DragScrollTransition {
        self.split_drag = None;
        self.sidebar_drag = None;
        self.pressed_link = None;
        self.dragging = false;
        self.app_button = None;
        self.set_drag_scroll(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_session::Direction;

    fn sample_app_button() -> AppButton {
        AppButton {
            pane: 1,
            button: MouseButton::Left,
            col: 2,
            row: 3,
            mods: Modifiers::default(),
            pixels: MousePixels {
                x: 20,
                y: 60,
                cell_width: 10,
                cell_height: 20,
            },
        }
    }

    #[test]
    fn drag_scroll_transitions_cover_start_update_stop() {
        let mut capture = PointerCapture::default();
        assert_eq!(capture.set_drag_scroll(0), DragScrollTransition::Unchanged);
        assert_eq!(capture.set_drag_scroll(3), DragScrollTransition::Started);
        assert_eq!(capture.drag_scroll(), 3);
        assert_eq!(capture.set_drag_scroll(3), DragScrollTransition::Unchanged);
        assert_eq!(capture.set_drag_scroll(-5), DragScrollTransition::Updated);
        assert_eq!(capture.drag_scroll(), -5);
        assert_eq!(capture.set_drag_scroll(0), DragScrollTransition::Stopped);
        assert_eq!(capture.drag_scroll(), 0);
    }

    #[test]
    fn capture_guards_and_cancel_clear_all_active_gestures() {
        let mut capture = PointerCapture::default();
        assert!(!capture.has_terminal_gesture());
        assert!(!capture.blocks_chrome());

        capture.start_split_drag(SplitDrag {
            pane: 1,
            direction: Direction::Right,
        });
        assert!(!capture.has_terminal_gesture());
        assert!(capture.blocks_chrome());

        capture.start_selection_drag(POINT { x: 12, y: 34 });
        assert_eq!(capture.set_drag_scroll(2), DragScrollTransition::Started);
        capture.start_sidebar_drag(8);
        capture.set_pressed_link(Some("https://example.com".to_owned()));
        capture.press_app_button(sample_app_button());
        assert!(capture.has_terminal_gesture());
        assert!(capture.blocks_chrome());
        assert!(capture.matches_app_button(MouseButton::Left));
        assert_eq!(capture.held_app_button(), Some(MouseButton::Left));

        assert_eq!(
            capture.cancel_active_capture(),
            DragScrollTransition::Stopped
        );
        assert!(!capture.is_dragging());
        assert!(!capture.has_terminal_gesture());
        assert!(!capture.blocks_chrome());
        assert!(capture.split_drag().is_none());
        assert!(capture.sidebar_drag().is_none());
        assert!(capture.take_pressed_link().is_none());
        assert!(capture.take_app_button().is_none());
        assert_eq!(capture.drag_scroll(), 0);
    }

    #[test]
    fn hover_and_cursor_leave_preserve_link_cursor_flag_for_invalidation() {
        let mut capture = PointerCapture::default();
        capture.on_cursor_moved(POINT { x: 50, y: 60 });
        assert_eq!(
            capture.inside_position().map(|pt| (pt.x, pt.y)),
            Some((50, 60))
        );
        assert!(capture.set_hover(Some(2), Some((4, 5))));
        assert!(!capture.set_hover(Some(2), Some((4, 5))));
        assert_eq!(capture.hovered_in_pane(2), Some((4, 5)));
        assert_eq!(capture.hovered_other_pane(1), Some((2, (4, 5))));
        assert!(capture.update_link_cursor(true));
        assert!(!capture.update_link_cursor(true));

        let (prev_pane, had_link) = capture.on_cursor_left();
        assert_eq!(prev_pane, Some(2));
        assert!(had_link);
        assert!(!capture.is_inside());
        assert!(capture.inside_position().is_none());
        assert!(capture.position().is_some());
        assert!(!capture.has_hover());
    }
}
