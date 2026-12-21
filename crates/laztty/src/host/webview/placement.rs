use crate::webview::Placement;
use laztty_geometry::{PixelPoint, PixelRect, SurfacePlacement};
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::Foundation::POINT;

pub(crate) fn to_rect(rect: PixelRect) -> RECT {
    RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn to_surface_placement(placement: Placement) -> SurfacePlacement {
    SurfacePlacement {
        bounds: PixelRect {
            left: placement.bounds.left,
            top: placement.bounds.top,
            right: placement.bounds.right,
            bottom: placement.bounds.bottom,
        },
        clip: PixelRect {
            left: placement.clip.left,
            top: placement.clip.top,
            right: placement.clip.right,
            bottom: placement.clip.bottom,
        },
    }
}

/// Boundary for windows-sys callers that keep their raw pointer type.
pub(crate) fn pointer_in_viewport(placement: Placement, point: POINT) -> (POINT, bool) {
    let (point, inside) = laztty_geometry::pointer_in_viewport(
        to_surface_placement(placement),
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
