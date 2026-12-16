//! Terminal pane ownership and tab layout for a local session.
#![forbid(unsafe_code)]

mod mux;
mod ssh;

pub use mux::snapshot::{MuxSnapshot, PaneKind, PaneSnapshot, TabSnapshot, ValidatedMux};
pub use mux::{
    Direction, EndOutcome, EndReason, FIRST_PANE_ID, Multiplexer, PaneId, PanePlacement,
    PaneProgram, PaneRect, PaneReservation, PlacePaneError, TabId, TabInfo, TabSummary,
    TerminalSlot,
};
pub use ssh::{InvalidSshDestination, InvalidSshHost, SSH_EXECUTABLE, SshDestination, SshHost};

/// Negative indices count from the end, saturating at the first tab.
pub fn resolve_tab_index(index: isize, tab_count: usize) -> Option<usize> {
    let index = if index < 0 {
        tab_count.saturating_sub(index.unsigned_abs())
    } else {
        usize::try_from(index).ok()?
    };
    (index < tab_count).then_some(index)
}
