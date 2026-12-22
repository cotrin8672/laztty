use laztty_geometry::{PixelPoint, SurfacePlacement};
use windows_sys::Win32::Foundation::POINT;

/// Boundary for windows-sys callers that keep their raw pointer type.
pub(crate) fn pointer_in_viewport(placement: SurfacePlacement, point: POINT) -> (POINT, bool) {
    let (point, inside) = laztty_geometry::pointer_in_viewport(
        placement,
        PixelPoint {
            x: point.x,
            y: point.y,
        },
    );
    (
        POINT {
            x: point.x,
            y: point.y,
        },
        inside,
    )
}
