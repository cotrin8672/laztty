use super::WebViewCells;
use crate::host::split_motion::{PanePixels, SplitFrame};
use crate::session_wire::PlacementSize;
use crate::webview::Placement;
use laztty_geometry::{ExtentRect, PixelPoint, PixelRect, SurfacePlacement, place_surface};
use laztty_render::GridPlacement;
use laztty_session::{PanePlacement, PaneRect};
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::Foundation::POINT;

impl WebViewCells {
    pub(crate) fn placement(
        &self,
        rect: PaneRect,
        split: Option<&SplitFrame>,
        body: GridPlacement,
        cell_size: (u32, u32),
        overlay_top: u32,
    ) -> Option<Placement> {
        let pane = PanePlacement {
            id: self.owner,
            rect,
        };
        let pixels = PanePixels::displayed(split, pane, body, cell_size);
        placement(
            self.origin,
            self.size,
            cell_size,
            GridPlacement {
                origin: pixels.origin,
                ..body
            },
            pixels.clip?,
            self.displacement,
            overlay_top,
        )
    }
}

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

pub(crate) fn placement(
    origin: (i32, i32),
    size: PlacementSize,
    cell_size: (u32, u32),
    grid: GridPlacement,
    pane_clip: ExtentRect,
    displacement: u32,
    overlay_top: u32,
) -> Option<Placement> {
    let placed = place_surface(
        origin,
        (size.cols, size.rows),
        cell_size,
        grid,
        pane_clip,
        displacement,
        overlay_top,
        Default::default(),
    )?;
    Some(Placement {
        bounds: to_rect(placed.bounds),
        clip: to_rect(placed.clip),
    })
}
