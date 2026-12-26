use crate::{surface::SurfaceOffset, *};

fn grid() -> GridPlacement {
    GridPlacement {
        viewport: kani::any(),
        origin: kani::any(),
    }
}

fn extent_rect() -> ExtentRect {
    ExtentRect {
        x: kani::any(),
        y: kani::any(),
        width: kani::any(),
        height: kani::any(),
    }
}

fn edge_rect() -> EdgeRect {
    EdgeRect {
        left: kani::any(),
        top: kani::any(),
        right: kani::any(),
        bottom: kani::any(),
    }
}

#[kani::proof]
fn extent_edges_saturate_without_wrapping() {
    let rect = extent_rect();
    let end = |origin: u32, len: u32| {
        u32::try_from(u64::from(origin) + u64::from(len)).unwrap_or(u32::MAX)
    };
    assert_eq!(
        rect.to_edges().as_array(),
        [
            rect.x,
            rect.y,
            end(rect.x, rect.width),
            end(rect.y, rect.height)
        ]
    );
}

#[kani::proof]
fn cell_pixel_and_local_pixel_total_and_consistent() {
    let g = grid();
    let size = kani::any();
    let cell: (i32, i32) = kani::any();
    assert_eq!(
        g.cell_pixel((0, 0), size),
        (g.origin.0.into(), g.origin.1.into())
    );
    let (x, y) = g.cell_pixel(cell, size);
    if let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) {
        assert_eq!(
            g.local_pixel((x, y)),
            (
                i64::from(cell.0) * i64::from(size.0),
                i64::from(cell.1) * i64::from(size.1)
            )
        );
    }
}

#[kani::proof]
fn at_cell_saturates_monotonically() {
    let g = grid();
    let cell: (u16, u16) = kani::any();
    let size = kani::any();
    let child = g.at_cell(cell, size);
    assert_eq!(child.viewport, g.viewport);
    let (x, y) = g.cell_pixel((cell.0.into(), cell.1.into()), size);
    assert_eq!(
        (i64::from(child.origin.0), i64::from(child.origin.1)),
        (x.min(i32::MAX.into()), y.min(i32::MAX.into()))
    );
    assert!(child.origin.0 >= g.origin.0 && child.origin.1 >= g.origin.1);
}

#[kani::proof]
fn clip_grid_exact_intersection() {
    let g = grid();
    let cells: (u16, u16) = kani::any();
    let size = kani::any();
    let p: (u32, u32) = kani::any();
    let (right, bottom) = g.cell_pixel((cells.0.into(), cells.1.into()), size);
    let expected = p.0 < g.viewport.0
        && p.1 < g.viewport.1
        && (i64::from(g.origin.0)..right).contains(&p.0.into())
        && (i64::from(g.origin.1)..bottom).contains(&p.1.into());
    let inside = g.clip_grid(cells, size).is_some_and(|clip| {
        let [x, y, w, h] = clip.as_array();
        assert!(w > 0 && h > 0 && x + w <= g.viewport.0 && y + h <= g.viewport.1);
        (x..x + w).contains(&p.0) && (y..y + h).contains(&p.1)
    });
    assert_eq!(inside, expected);
}

#[kani::proof]
fn clip_cell_span_exact_and_in_bounds() {
    let (origin, offset, len, limit) = kani::any();
    let p: i64 = kani::any();
    let start = i64::from(origin) + i64::from(offset);
    let inside = clip_cell_span(origin, offset, len, limit).is_some_and(|r| {
        assert!(r.start < r.end && r.end <= limit);
        (i64::from(r.start)..i64::from(r.end)).contains(&p)
    });
    assert_eq!(
        inside,
        (0..i64::from(limit)).contains(&p) && (start..start + i64::from(len)).contains(&p)
    );
}

#[kani::proof]
fn place_surface_and_pointer_in_viewport_consistent() {
    let pane = extent_rect();
    let overlay = kani::any();
    let offset = SurfaceOffset {
        own: kani::any(),
        inherited: kani::any(),
    };
    if let Some(view) = place_surface(
        kani::any(),
        kani::any(),
        kani::any(),
        grid(),
        pane,
        kani::any(),
        overlay,
        offset,
    ) {
        let b = view.bounds;
        let c = view.clip;
        let left = i64::from(b.left) + i64::from(c.left);
        let right = i64::from(b.left) + i64::from(c.right);
        let top = i64::from(b.top) + i64::from(c.top);
        let bottom = i64::from(b.top) + i64::from(c.bottom);
        assert_eq!(left, i64::from(b.left).max(pane.x.into()));
        assert_eq!(
            right,
            i64::from(b.right).min(i64::from(pane.x) + i64::from(pane.width))
        );
        assert_eq!(top, i64::from(b.top).max(pane.y.max(overlay).into()));
        assert_eq!(
            bottom,
            i64::from(b.bottom).min(i64::from(pane.y) + i64::from(pane.height))
        );
        assert!(left < right && top < bottom);
        let point = PixelPoint {
            x: kani::any(),
            y: kani::any(),
        };
        let (local, inside) = pointer_in_viewport(view, point);
        assert_eq!(
            inside,
            (left..right).contains(&point.x.into()) && (top..bottom).contains(&point.y.into())
        );
        if inside {
            assert_eq!(i64::from(local.x), i64::from(point.x) - i64::from(b.left));
            assert_eq!(i64::from(local.y), i64::from(point.y) - i64::from(b.top));
        }
    }
}

#[kani::proof]
#[kani::unwind(6)]
fn facing_padding_no_overflow_and_preserves_gutter() {
    let neighbors = [edge_rect(), edge_rect(), edge_rect()];
    facing_padding(
        edge_rect(),
        &neighbors,
        kani::any(),
        kani::any(),
        kani::any(),
    );
    let gap = kani::any();
    let gutter = kani::any();
    let panes = [
        EdgeRect {
            bottom: 1,
            ..EdgeRect::default()
        },
        EdgeRect {
            left: gap,
            top: 0,
            right: gap,
            bottom: 1,
        },
    ];
    let left = facing_padding(panes[0], &panes[1..], 0, gutter, [gap, 0]);
    let right = facing_padding(panes[1], &panes[..1], 0, gutter, [gap, 0]);
    assert_eq!(left[2] + right[0], gap.saturating_sub(gutter));
}

#[kani::proof]
#[kani::unwind(6)]
fn separated_padding_keeps_diagonal_cards_apart() {
    let x: u32 = kani::any();
    let y: u32 = kani::any();
    kani::assume(x > 0 && y > 0);
    let panes = [
        EdgeRect::default(),
        EdgeRect {
            left: x,
            top: y,
            right: x,
            bottom: y,
        },
    ];
    let pads: [[u32; 4]; 2] = kani::any();
    let a = separated_padding(0, &panes, &pads);
    let b = separated_padding(1, &panes, &pads);
    for edge in 0..4 {
        assert!(a[edge] <= pads[0][edge]);
        assert!(b[edge] <= pads[1][edge]);
    }
    let sum_x = u64::from(a[2]) + u64::from(b[0]);
    let sum_y = u64::from(a[3]) + u64::from(b[1]);
    let (gap_x, gap_y) = (u64::from(x), u64::from(y));
    // Require a gap on at least one axis, or allow the corners to meet.
    assert!(sum_x < gap_x || sum_y < gap_y || (sum_x == gap_x && sum_y == gap_y));
}

/// The spring's no-overshoot precondition: whatever speed a previous glide
/// carries (including NaN or infinity), a glide toward a finite distance starts
/// no faster than the exponential closing speed and never against its
/// direction, so `c = speed - distance / TAU` never pulls the gap past zero.
#[kani::proof]
fn wheel_launch_speed_never_outruns_the_closing_speed() {
    use crate::wheel_curve::{TAU_MS, launch_speed};
    let distance: f64 = kani::any();
    let carried: Option<f64> = kani::any();
    kani::assume(distance.is_finite() && distance != 0.);
    let speed = launch_speed(distance, carried);
    let closing = distance / TAU_MS;
    assert!(speed.is_finite());
    assert!(speed == 0. || (speed > 0.) == (distance > 0.));
    assert!(speed.abs() <= closing.abs());
    assert!((speed - closing) * distance <= 0.);
}
