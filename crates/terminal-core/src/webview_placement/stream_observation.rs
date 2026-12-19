use super::{Extent, InlineTicket, WebviewChange, WebviewPlacement};
use crate::{Screen, Size, control_strings::ControlStrings};

pub(super) const INSTANCE: &str = "0123456789abcdef0123456789abcdef";
pub(super) const OTHER: &str = "fedcba9876543210fedcba9876543210";
pub(super) const COLS: u16 = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) cells: Vec<String>,
    cursor: Option<(u16, u16)>,
    pub(super) placements: Vec<WebviewPlacement>,
    pub(super) changes: Vec<WebviewChange>,
    pub(super) replies: Vec<Vec<u8>>,
}

#[cfg(test)]
pub(super) fn observe(output: &[u8], cuts: impl IntoIterator<Item = usize>) -> Observation {
    capture(output, cuts, false)
}

pub(super) fn capture(
    output: &[u8],
    cuts: impl IntoIterator<Item = usize>,
    preview: bool,
) -> Observation {
    let mut screen = Screen::new(Size::new(COLS, 6).unwrap()).unwrap();
    if preview {
        assert!(screen.ghostty.enable_apc_v2());
    }
    // Existing placements make each type of unmount observable.
    for (instance, col) in [(INSTANCE, 0), (OTHER, 2)] {
        let id = InlineTicket::parse(instance.as_bytes()).unwrap();
        assert!(screen.ghostty.register(id));
        screen
            .ghostty
            .mount(id, col, 0, Extent::new(2, 1).unwrap())
            .unwrap();
    }
    screen.ghostty.take_changes();

    let mut controls = ControlStrings::default();
    let mut start = 0;
    for end in cuts.into_iter().chain([output.len()]) {
        controls.advance(&mut screen, &output[start..end]);
        start = end;
    }
    let frame = screen.frame_with_overscan(false);
    Observation {
        cells: frame
            .cells
            .iter()
            .map(|cell| cell.text.to_string())
            .collect(),
        cursor: frame.input_position,
        placements: frame.webviews,
        changes: screen.ghostty.take_changes(),
        replies: screen.take_replies(),
    }
}
