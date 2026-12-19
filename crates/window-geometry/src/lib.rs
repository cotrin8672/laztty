//! OS- and GPU-independent window layout, clipping, and motion geometry.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), warn(clippy::cast_possible_wrap, clippy::unwrap_used))]

#[warn(clippy::cast_possible_truncation)]
pub mod grid;
pub mod pane_cards;
#[warn(clippy::cast_possible_truncation)]
mod rect;
#[warn(clippy::cast_possible_truncation)]
pub mod surface;
pub mod wheel_curve;

#[cfg(kani)]
#[path = "../tests/kani/proofs.rs"]
mod proofs;

pub use grid::GridPlacement;
pub use pane_cards::{corner_safe_radius, facing_padding, separated_padding};
pub use rect::{EdgeRect, ExtentRect};
pub use surface::{PixelPoint, PixelRect, SurfacePlacement, place_surface, pointer_in_viewport};
pub use wheel_curve::WheelCurve;

/// Intersect a translated half-open cell span with the visible grid.
#[warn(clippy::cast_possible_truncation)]
pub fn clip_cell_span(
    origin: i32,
    offset: u16,
    len: u16,
    limit: u16,
) -> Option<std::ops::Range<u16>> {
    let start = i64::from(origin) + i64::from(offset);
    let end = (start + i64::from(len)).min(i64::from(limit));
    let start = start.max(0);
    (start < end).then_some(u16::try_from(start).ok()?..u16::try_from(end).ok()?)
}
