//! Terminal pane ownership and tab layout for a local session.

mod mux;

pub use mux::{
    Direction, EndOutcome, EndReason, Multiplexer, PaneId, PanePlacement, PaneRect, TabId, TabInfo,
};

/// Negative indices count from the end, saturating at the first tab.
pub fn resolve_tab_index(index: isize, tab_count: usize) -> Option<usize> {
    let index = if index < 0 {
        tab_count.saturating_sub(index.unsigned_abs())
    } else {
        index as usize
    };
    (index < tab_count).then_some(index)
}
