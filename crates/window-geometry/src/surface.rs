use crate::{ExtentRect, GridPlacement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelPoint {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfacePlacement {
    /// Full bounds in physical pixels relative to the terminal window.
    pub bounds: PixelRect,
    /// Visible bounds in physical pixels relative to the surface itself.
    pub clip: PixelRect,
}

impl SurfacePlacement {
    pub fn has_visible_area(self) -> bool {
        self.clip.left < self.clip.right && self.clip.top < self.clip.bottom
    }
}

pub fn pointer_in_viewport(placement: SurfacePlacement, point: PixelPoint) -> (PixelPoint, bool) {
    let point = PixelPoint {
        x: point.x.saturating_sub(placement.bounds.left),
        y: point.y.saturating_sub(placement.bounds.top),
    };
    let inside = (placement.clip.left..placement.clip.right).contains(&point.x)
        && (placement.clip.top..placement.clip.bottom).contains(&point.y);
    (point, inside)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceOffset {
    pub own: (u16, u16),
    pub inherited: (u16, u16),
}

#[allow(clippy::too_many_arguments)]
pub fn place_surface(
    (column, row): (i32, i32),
    (cols, rows): (u16, u16),
    cell_size: (u32, u32),
    grid: GridPlacement,
    pane: ExtentRect,
    displacement: u32,
    overlay_top: u32,
    offset: SurfaceOffset,
) -> Option<SurfacePlacement> {
    let pane_right = i64::from(pane.x) + i64::from(pane.width);
    let pane_bottom = i64::from(pane.y) + i64::from(pane.height);
    let (left, top) = grid.cell_pixel((column, row), cell_size);
    // Inherit the parent's physical sub-cell shift even when the sum
    // crosses a cell boundary. Re-clamp each contribution after zoom/DPI.
    let shift = |own: u16, inherited: u16, dimension: u32| {
        let cap = i64::from(dimension.saturating_sub(1));
        i64::from(own).min(cap) + i64::from(inherited).min(cap)
    };
    let left = left.checked_add(shift(offset.own.0, offset.inherited.0, cell_size.0))?;
    let top = top
        .checked_add(i64::from(displacement))?
        .checked_add(shift(offset.own.1, offset.inherited.1, cell_size.1))?;
    let right = left.checked_add(i64::from(cols) * i64::from(cell_size.0))?;
    let bottom = top.checked_add(i64::from(rows) * i64::from(cell_size.1))?;
    let clip_left = left.max(i64::from(pane.x));
    let clip_top = top.max(i64::from(pane.y)).max(i64::from(overlay_top));
    let clip_right = right.min(pane_right);
    let clip_bottom = bottom.min(pane_bottom);
    if clip_right <= clip_left || clip_bottom <= clip_top {
        return None;
    }
    Some(SurfacePlacement {
        bounds: PixelRect {
            left: i32::try_from(left).ok()?,
            top: i32::try_from(top).ok()?,
            right: i32::try_from(right).ok()?,
            bottom: i32::try_from(bottom).ok()?,
        },
        clip: PixelRect {
            left: i32::try_from(clip_left - left).ok()?,
            top: i32::try_from(clip_top - top).ok()?,
            right: i32::try_from(clip_right - left).ok()?,
            bottom: i32::try_from(clip_bottom - top).ok()?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane_placement(
        origin: (i32, i32),
        size: (u16, u16),
        pane: [u16; 4],
        cell_size: (u32, u32),
        body: GridPlacement,
        displacement: u32,
    ) -> Option<SurfacePlacement> {
        let grid = body.at_cell((pane[0], pane[1]), cell_size);
        let clip = grid.clip_grid((pane[2], pane[3]), cell_size)?;
        place_surface(
            origin,
            size,
            cell_size,
            grid,
            clip,
            displacement,
            0,
            SurfaceOffset::default(),
        )
    }

    fn body(viewport: (u32, u32)) -> GridPlacement {
        GridPlacement {
            origin: (0, 1),
            viewport,
        }
    }

    #[test]
    fn visibility_depends_on_the_local_clip_not_the_window_bounds() {
        let bounds = PixelRect {
            left: -30,
            top: -20,
            right: 40,
            bottom: 60,
        };
        for (width, height, visible) in [
            (1, 1, true),
            (0, 1, false),
            (1, 0, false),
            (-1, 1, false),
            (1, -1, false),
        ] {
            let clip = PixelRect {
                left: 30,
                top: 20,
                right: 30 + width,
                bottom: 20 + height,
            };
            assert_eq!(
                SurfacePlacement { bounds, clip }.has_visible_area(),
                visible
            );
        }
    }

    #[test]
    fn inherited_offsets_are_clamped_separately_before_clipping_and_hit_testing() {
        let place = |cell| {
            place_surface(
                (-2, -2),
                (1, 1),
                cell,
                body((40, 50)),
                ExtentRect::from_xywh([0, 1, 40, 49]),
                1,
                3,
                SurfaceOffset {
                    own: (20, 18),
                    inherited: (12, 30),
                },
            )
        };
        let view = place((10, 20)).unwrap();
        assert_eq!(
            view.bounds,
            PixelRect {
                left: -2,
                top: -1,
                right: 8,
                bottom: 19
            }
        );
        assert_eq!(
            view.clip,
            PixelRect {
                left: 2,
                top: 4,
                right: 10,
                bottom: 20
            }
        );
        assert_eq!(
            pointer_in_viewport(view, PixelPoint { x: 0, y: 3 }),
            (PixelPoint { x: 2, y: 4 }, true)
        );
        for point in [PixelPoint { x: 0, y: 2 }, PixelPoint { x: 8, y: 3 }] {
            assert!(!pointer_in_viewport(view, point).1);
        }
        assert_eq!(
            place((5, 9)).unwrap().bounds,
            PixelRect {
                left: -2,
                top: 0,
                right: 3,
                bottom: 9
            }
        );
        assert_eq!(place((1, 1)), None);
    }

    #[test]
    fn hit_test_matches_visible_pixels_for_small_grids() {
        let pane = [1, 1, 3, 2];
        let size = (2, 2);
        for (cw, ch) in [(1, 1), (2, 3), (3, 2)] {
            for origin in [(-3, -2), (0, 0), (2, 1)] {
                let body = GridPlacement {
                    origin,
                    viewport: (10, 9),
                };
                let px = origin.0 + cw;
                let py = origin.1 + ch;
                for (col, row) in [(-2, -1), (-1, 0), (0, 0), (2, 1), (3, 2)] {
                    for offset in 0..ch {
                        let left = px + col * cw;
                        let top = py + row * ch + offset;
                        let view = pane_placement(
                            (col, row),
                            size,
                            pane,
                            (u32::try_from(cw).unwrap(), u32::try_from(ch).unwrap()),
                            body,
                            u32::try_from(offset).unwrap(),
                        );
                        let mut visible = false;
                        for y in -1..=9 {
                            for x in -1..=10 {
                                let expected = (0..10).contains(&x)
                                    && (0..9).contains(&y)
                                    && (px..px + 3 * cw).contains(&x)
                                    && (py..py + 2 * ch).contains(&y)
                                    && (left..left + 2 * cw).contains(&x)
                                    && (top..top + 2 * ch).contains(&y);
                                visible |= expected;
                                let hit = view.and_then(|v| {
                                    let (local, inside) =
                                        pointer_in_viewport(v, PixelPoint { x, y });
                                    inside.then_some((local.x, local.y))
                                });
                                assert_eq!(
                                    hit,
                                    expected.then_some((x - left, y - top)),
                                    "point=({x},{y}) grid={origin:?} anchor=({col},{row}) offset={offset}"
                                );
                            }
                        }
                        assert_eq!(view.is_some(), visible);
                    }
                }
            }
        }
    }

    #[test]
    fn pixel_displacement_reveals_a_clipped_view_without_resizing_it() {
        let pane = [2, 3, 12, 6];
        let size = (4, 1);
        let metrics = (10, 20);
        let body = body((180, 220));
        assert!(pane_placement((1, -1), size, pane, metrics, body, 0).is_none());
        let shown = pane_placement((1, -1), size, pane, metrics, body, 7).unwrap();
        assert_eq!((shown.bounds.top, shown.bounds.bottom), (48, 68));
        assert_eq!((shown.clip.top, shown.clip.bottom), (13, 20));
        let (local, hit) = pointer_in_viewport(shown, PixelPoint { x: 31, y: 67 });
        assert_eq!((local.x, local.y, hit), (1, 19, true));
        assert!(!pointer_in_viewport(shown, PixelPoint { x: 31, y: 68 }).1);
    }

    #[test]
    fn clip_respects_pane_and_body_without_resizing_the_viewport() {
        let size = (8, 5);
        let pane = [4, 2, 8, 5];
        let clipped = pane_placement((6, 2), size, pane, (10, 20), body((185, 125)), 0).unwrap();
        assert_eq!(
            clipped.bounds,
            PixelRect {
                left: 100,
                top: 81,
                right: 180,
                bottom: 181,
            }
        );
        assert_eq!(
            clipped.clip,
            PixelRect {
                left: 0,
                top: 0,
                right: 20,
                bottom: 44,
            }
        );
        assert!(pane_placement((6, 2), size, pane, (10, 20), body((99, 125)), 0).is_none());
        let (inside_point, inside) = pointer_in_viewport(clipped, PixelPoint { x: 119, y: 124 });
        assert_eq!((inside_point.x, inside_point.y, inside), (19, 43, true));
        assert!(!pointer_in_viewport(clipped, PixelPoint { x: 120, y: 124 }).1);
        assert!(!pointer_in_viewport(clipped, PixelPoint { x: 119, y: 125 }).1);
    }

    #[test]
    fn scrolled_anchor_keeps_its_negative_origin_and_only_routes_visible_pixels() {
        let size = (4, 4);
        let pane = [2, 1, 8, 8];
        let placed = |row| pane_placement((1, row), size, pane, (10, 20), body((120, 180)), 0);
        let initial = placed(1).unwrap();
        let clipped = placed(-2).unwrap();
        assert_eq!(initial.bounds.top, 41);
        assert_eq!(
            clipped.bounds,
            PixelRect {
                left: 30,
                top: -19,
                right: 70,
                bottom: 61,
            }
        );
        assert_eq!(
            clipped.clip,
            PixelRect {
                left: 0,
                top: 40,
                right: 40,
                bottom: 80,
            }
        );
        assert!(!pointer_in_viewport(clipped, PixelPoint { x: 30, y: 20 }).1);
        let (point, inside) = pointer_in_viewport(clipped, PixelPoint { x: 30, y: 21 });
        assert_eq!((point.x, point.y, inside), (0, 40, true));
        assert!(placed(-4).is_none());
        assert_eq!(placed(1), Some(initial));
    }

    #[test]
    fn top_overlay_clips_surface_display_and_hits_without_changing_bounds() {
        let cell = (10, 20);
        let grid = GridPlacement {
            origin: (14, 15),
            viewport: (300, 240),
        };
        let pane_clip = grid.clip_grid((20, 10), cell).unwrap();
        let base = place_surface(
            (0, 0),
            (8, 3),
            cell,
            grid,
            pane_clip,
            0,
            0,
            SurfaceOffset::default(),
        )
        .unwrap();
        assert_eq!(
            base.bounds,
            PixelRect {
                left: 14,
                top: 15,
                right: 94,
                bottom: 75,
            }
        );
        assert_eq!(
            base.clip,
            PixelRect {
                left: 0,
                top: 0,
                right: 80,
                bottom: 60,
            }
        );

        for (overlay, expected_clip_top) in [(20, 5), (26, 11)] {
            let masked = place_surface(
                (0, 0),
                (8, 3),
                cell,
                grid,
                pane_clip,
                0,
                overlay,
                SurfaceOffset::default(),
            )
            .unwrap();
            assert_eq!(masked.bounds, base.bounds);
            assert_eq!(
                masked.clip,
                PixelRect {
                    left: 0,
                    top: expected_clip_top,
                    right: 80,
                    bottom: 60,
                }
            );
            assert!(
                !pointer_in_viewport(
                    masked,
                    PixelPoint {
                        x: 20,
                        y: overlay as i32 - 1,
                    },
                )
                .1
            );
            let (local, inside) = pointer_in_viewport(
                masked,
                PixelPoint {
                    x: 20,
                    y: overlay as i32,
                },
            );
            assert_eq!((local.x, local.y, inside), (6, expected_clip_top, true));
        }

        assert!(
            place_surface(
                (0, 0),
                (8, 3),
                cell,
                grid,
                pane_clip,
                0,
                75,
                SurfaceOffset::default()
            )
            .is_none()
        );
    }
}
