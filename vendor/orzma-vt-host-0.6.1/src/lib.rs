//! Terminal-independent boundary types required by the upstream Orzma WebView host.

mod placement;
mod signal;

pub use signal::VtSignal;

pub mod prelude {
    pub use crate::placement::{InstanceId, PlacementSize};
    pub use crate::{GridColumn, ScreenLine, VtSignal};
}

/// A zero-based row of the active screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct ScreenLine(pub u16);

impl ScreenLine {
    /// The top row of the active screen.
    pub const TOP: ScreenLine = ScreenLine(0);
}

/// A 0-based grid column.
///
/// Columns are shared between the grid and viewport spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridColumn(pub u16);
