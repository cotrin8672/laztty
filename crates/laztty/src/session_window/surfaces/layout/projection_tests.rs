use super::*;
use crate::host::webview::placement::pointer_in_viewport;
use crate::session_wire::PlacementSize;
use laztty_geometry::PixelRect;
use laztty_session::{PanePlacement, PaneRect};
use windows_sys::Win32::Foundation::POINT;

fn anchor((col, row): (i32, i32), size: PlacementSize) -> WebviewPlacement {
    WebviewPlacement {
        col,
        row,
        cols: size.cols,
        rows: size.rows,
        ..Default::default()
    }
}

fn pane_placement(
    (column, row): (i32, i32),
    size: PlacementSize,
    pane: PaneRect,
    cell_size: (u32, u32),
    body: GridPlacement,
    displacement: u32,
) -> Option<SurfacePlacement> {
    let pixels = PanePixels::for_placement(body, pane, cell_size);
    projected(
        &anchor((column, row), size),
        body,
        pixels,
        cell_size,
        displacement,
        0,
    )
}

fn body(viewport: (u32, u32)) -> GridPlacement {
    GridPlacement {
        origin: (0, 1),
        viewport,
    }
}

#[test]
fn clipped_pane_grid_has_positive_area_in_window_coordinates() {
    let clip = |origin| {
        GridPlacement {
            origin,
            viewport: (7, 5),
        }
        .clip_grid((3, 2), (2, 2))
        .map(laztty_geometry::ExtentRect::as_array)
    };
    assert_eq!(clip((-6, 0)), None);
    assert_eq!(clip((0, -4)), None);
    assert_eq!(clip((7, 0)), None);
    assert_eq!(clip((0, 5)), None);
    assert_eq!(clip((-5, -3)), Some([0, 0, 1, 1]));
    assert_eq!(clip((6, 4)), Some([6, 4, 1, 1]));
    assert_eq!(clip((2, 2)), Some([2, 2, 5, 3]));
}

#[test]
fn hit_test_matches_visible_pixels_for_small_grids() {
    // A pixel belongs to the view exactly when the window, pane, and
    // unclipped WebView all contain it. Enumerate pixels independently
    // of the production clip rectangle, including each exclusive edge.
    let pane = PaneRect {
        x: 1,
        y: 1,
        w: 3,
        h: 2,
    };
    let size = PlacementSize { cols: 2, rows: 2 };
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
                                let (local, inside) = pointer_in_viewport(v, POINT { x, y });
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
fn moving_split_reveals_only_visible_dom_pixels_without_resizing_the_view() {
    let cell = (10, 20);
    use crate::host::split_motion::{SplitAnimation, tests::fixture_frame};
    let pane = |id, x, w| PanePlacement {
        id,
        rect: PaneRect { x, y: 0, w, h: 4 },
    };
    let before = [pane(1, 0, 15)];
    let after = [pane(1, 0, 7), pane(2, 8, 7)];
    let body = GridPlacement {
        origin: (0, 20),
        viewport: (150, 100),
    };
    let motion = SplitAnimation::new(&before, &after, body, cell, None, |_| {
        Some(fixture_frame(15, 4))
    })
    .unwrap();
    let pixels = PanePixels::displayed(Some(&motion.sample(0.5)), after[1], body, cell);
    let view = projected(
        &anchor((0, -1), PlacementSize { cols: 8, rows: 3 }),
        body,
        pixels,
        cell,
        7,
        0,
    )
    .unwrap();
    assert_eq!((view.bounds.left, view.bounds.top), (115, 7));
    assert_eq!(
        (
            view.bounds.right - view.bounds.left,
            view.bounds.bottom - view.bounds.top
        ),
        (80, 60)
    );
    let hit = |x, y| {
        let (local, inside) = pointer_in_viewport(view, POINT { x, y });
        inside.then_some((local.x, local.y))
    };
    assert_eq!(hit(114, 25), None);
    assert_eq!(hit(115, 19), None);
    assert_eq!(hit(115, 20), Some((0, 13)));
    assert_eq!(hit(149, 66), Some((34, 59)));
    assert_eq!(hit(150, 66), None);
    assert_eq!(hit(149, 67), None);
}

#[test]
fn pixel_displacement_reveals_a_clipped_view_without_resizing_it() {
    let pane = PaneRect {
        x: 2,
        y: 3,
        w: 12,
        h: 6,
    };
    let size = PlacementSize { cols: 4, rows: 1 };
    let metrics = (10, 20);
    let body = body((180, 220));
    assert!(pane_placement((1, -1), size, pane, metrics, body, 0).is_none());
    let shown = pane_placement((1, -1), size, pane, metrics, body, 7).unwrap();
    assert_eq!((shown.bounds.top, shown.bounds.bottom), (48, 68));
    assert_eq!((shown.clip.top, shown.clip.bottom), (13, 20));
    let (local, hit) = pointer_in_viewport(shown, POINT { x: 31, y: 67 });
    assert_eq!((local.x, local.y, hit), (1, 19, true));
    assert!(!pointer_in_viewport(shown, POINT { x: 31, y: 68 }).1);
    let grid = body.at_cell((pane.x, pane.y), metrics);
    let row = |y| {
        let (_, y) = grid.local_pixel((31, y));
        crate::host::pointer::shifted_row(y, metrics.1, 7)
    };
    assert_eq!(row(61), -1);
    assert_eq!(row(67), -1);
    assert_eq!(row(68), 0);
}

#[test]
fn clip_respects_pane_and_body_without_resizing_the_viewport() {
    let size = PlacementSize { cols: 8, rows: 5 };
    let pane = PaneRect {
        x: 4,
        y: 2,
        w: 8,
        h: 5,
    };
    let clipped = pane_placement((6, 2), size, pane, (10, 20), body((185, 125)), 0).unwrap();
    assert_eq!(
        clipped.bounds,
        PixelRect {
            left: 100,
            top: 81,
            right: 180,
            bottom: 181
        }
    );
    assert_eq!(
        clipped.clip,
        PixelRect {
            left: 0,
            top: 0,
            right: 20,
            bottom: 44
        }
    );

    let wider = PaneRect {
        w: 14,
        h: 7,
        ..pane
    };
    let restored = pane_placement((6, 2), size, wider, (10, 20), body((200, 200)), 0).unwrap();
    assert_eq!(restored.bounds, clipped.bounds);
    assert_eq!(
        restored.clip,
        PixelRect {
            left: 0,
            top: 0,
            right: 80,
            bottom: 100
        }
    );
    assert!(pane_placement((6, 2), size, pane, (10, 20), body((99, 125)), 0).is_none());
    let (inside_point, inside) = pointer_in_viewport(clipped, POINT { x: 119, y: 124 });
    assert_eq!((inside_point.x, inside_point.y, inside), (19, 43, true));
    assert!(!pointer_in_viewport(clipped, POINT { x: 120, y: 124 }).1);
    assert!(!pointer_in_viewport(clipped, POINT { x: 119, y: 125 }).1);
}

#[test]
fn scrolled_anchor_keeps_its_negative_origin_and_only_routes_visible_pixels() {
    let size = PlacementSize { cols: 4, rows: 4 };
    let pane = PaneRect {
        x: 2,
        y: 1,
        w: 8,
        h: 8,
    };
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
            bottom: 61
        }
    );
    assert_eq!(
        clipped.clip,
        PixelRect {
            left: 0,
            top: 40,
            right: 40,
            bottom: 80
        }
    );
    assert!(!pointer_in_viewport(clipped, POINT { x: 30, y: 20 }).1);
    let (point, inside) = pointer_in_viewport(clipped, POINT { x: 30, y: 21 });
    assert_eq!((point.x, point.y, inside), (0, 40, true));
    assert!(placed(-4).is_none());
    assert_eq!(placed(1), Some(initial));
}

#[test]
fn top_overlay_clips_webview_display_and_hits_without_changing_bounds() {
    let pane = PaneRect {
        x: 0,
        y: 0,
        w: 20,
        h: 10,
    };
    let size = PlacementSize { cols: 8, rows: 3 };
    let cell = (10, 20);
    let body = GridPlacement {
        origin: (14, 15),
        viewport: (300, 240),
    };
    let pixels = PanePixels::for_placement(body, pane, cell);
    let place = |overlay| projected(&anchor((0, 0), size), body, pixels, cell, 0, overlay);
    let base = place(0).unwrap();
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
    let (local, inside) = pointer_in_viewport(base, POINT { x: 20, y: 15 });
    assert_eq!((local.x, local.y, inside), (6, 0, true));

    for (overlay, expected_clip_top) in [(20, 5), (26, 11)] {
        let masked = place(overlay).unwrap();
        assert_eq!(
            masked.bounds, base.bounds,
            "overlay={overlay} must not resize or move the browser viewport"
        );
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
                POINT {
                    x: 20,
                    y: overlay as i32 - 1
                }
            )
            .1
        );
        let (local, inside) = pointer_in_viewport(
            masked,
            POINT {
                x: 20,
                y: overlay as i32,
            },
        );
        assert_eq!((local.x, local.y, inside), (6, expected_clip_top, true));
    }

    assert!(place(75).is_none());
}
