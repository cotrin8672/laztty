//! OS- and GPU-independent window layout, clipping, and motion geometry.

pub mod grid;
pub mod pane_cards;
pub mod surface;
pub mod wheel_curve;

pub use grid::GridPlacement;
pub use pane_cards::{corner_safe_radius, facing_padding, separated_padding};
pub use surface::{
    PixelPoint, PixelRect, SurfaceOffset, SurfacePlacement, place_surface, pointer_in_viewport,
};
pub use wheel_curve::WheelCurve;
