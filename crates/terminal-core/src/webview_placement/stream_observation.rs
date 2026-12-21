use super::WebviewPlacement;
use crate::{Screen, Size, control_strings::ControlStrings};

pub(super) const COLS: u16 = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) cells: Vec<String>,
    cursor: Option<(u16, u16)>,
    pub(super) placements: Vec<WebviewPlacement>,
    pub(super) replies: Vec<Vec<u8>>,
}

pub(super) fn capture(output: &[u8], cuts: impl IntoIterator<Item = usize>) -> Observation {
    let mut screen = Screen::new(Size::new(COLS, 6).unwrap()).unwrap();
    assert!(screen.ghostty.enable_apc_v2());
    let mut controls = ControlStrings::default();
    let mut start = 0;
    for end in cuts.into_iter().chain([output.len()]) {
        controls.advance(&mut screen, &output[start..end]);
        start = end;
    }
    let frame = screen.frame_with_overscan(false);
    let mut placements = frame.webviews;
    // Each Terminal has a different namespace; identify the exact same
    // placement serials across splits without hiding within-pane mismatch.
    let mut namespace = None;
    for placement in &mut placements {
        let id = &mut placement.id;
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let (prefix, _) = id.split_at(16);
        let prefix = u64::from_str_radix(prefix, 16).unwrap();
        assert_eq!(*namespace.get_or_insert(prefix), prefix);
        id.replace_range(..16, "0000000000000000");
    }
    Observation {
        cells: frame
            .cells
            .iter()
            .map(|cell| cell.text.to_string())
            .collect(),
        cursor: frame.input_position,
        placements,
        replies: screen.take_replies(),
    }
}
