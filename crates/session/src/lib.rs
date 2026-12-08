//! Terminal pane ownership and tab layout for a local session.

mod mux;

pub use mux::{
    Direction, EndOutcome, EndReason, Multiplexer, PaneId, PanePlacement, PaneRect, TabId, TabInfo,
};
