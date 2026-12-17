//! Terminal pane ownership and tab layout for a local session.
#![forbid(unsafe_code)]

#[cfg(feature = "runtime")]
mod mux;
mod ssh;
mod values;

#[cfg(feature = "runtime")]
pub use mux::snapshot::{MuxSnapshot, PaneKind, PaneSnapshot, TabSnapshot, ValidatedMux};
#[cfg(feature = "runtime")]
pub use mux::{
    EndOutcome, EndReason, Multiplexer, PaneProgram, PaneReservation, PlacePaneError, TabId,
    TabInfo, TerminalSlot,
};
pub use ssh::{InvalidSshDestination, InvalidSshHost, SSH_EXECUTABLE, SshDestination, SshHost};
pub use values::{Direction, FIRST_PANE_ID, PaneId, PanePlacement, PaneRect, TabSummary};

/// Negative indices count from the end, saturating at the first tab.
pub fn resolve_tab_index(index: isize, tab_count: usize) -> Option<usize> {
    let index = if index < 0 {
        tab_count.saturating_sub(index.unsigned_abs())
    } else {
        usize::try_from(index).ok()?
    };
    (index < tab_count).then_some(index)
}
