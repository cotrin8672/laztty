//! Viewport placement geometry and focus events.
use windows::Win32::Foundation::RECT;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// The entire viewport, in physical pixels relative to the terminal HWND.
    pub bounds: RECT,
    /// The visible part of the viewport, in physical pixels relative to the visual.
    pub clip: RECT,
}

impl Placement {
    pub(super) fn has_visible_area(self) -> bool {
        self.clip.left < self.clip.right && self.clip.top < self.clip.bottom
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FocusEvent {
    GotFocus,
    LostFocus,
    MoveFocusRequested,
}
