use crate::EdgeRect;

/// Compute padding around a pane card's four edges based on neighboring panes.
pub fn facing_padding(
    bounds: EdgeRect,
    neighbors: &[EdgeRect],
    margin: u32,
    gutter: u32,
    separator: [u32; 2],
) -> [u32; 4] {
    let bounds = bounds.as_array();
    let mut nearest = [None::<u32>; 4];
    for &other in neighbors {
        let other = other.as_array();
        for axis in 0..2 {
            let cross = 1 - axis;
            if bounds[cross + 2] <= other[cross] || other[cross + 2] <= bounds[cross] {
                continue;
            }
            if let Some(gap) = bounds[axis].checked_sub(other[axis + 2]) {
                nearest[axis] = Some(nearest[axis].unwrap_or(gap).min(gap));
            }
            if let Some(gap) = other[axis].checked_sub(bounds[axis + 2]) {
                nearest[axis + 2] = Some(nearest[axis + 2].unwrap_or(gap).min(gap));
            }
        }
    }
    std::array::from_fn(|edge| {
        if let Some(gap) = nearest[edge].filter(|&gap| gap <= separator[edge % 2]) {
            let available = gap.saturating_sub(gutter);
            // Give one side the remainder so odd separator sizes retain the same gutter.
            if edge < 2 {
                available.div_ceil(2)
            } else {
                available / 2
            }
        } else {
            margin
        }
    })
}

/// Clamp a pane card's padding to keep diagonally facing cards apart.
/// The cards may still meet at a single corner.
pub fn separated_padding(index: usize, panes: &[EdgeRect], padding: &[[u32; 4]]) -> [u32; 4] {
    let (Some(&bounds), Some(&own)) = (panes.get(index), padding.get(index)) else {
        return [0; 4];
    };
    let bounds = bounds.as_array();
    let mut safe = own;
    for (&other, pad) in panes.iter().zip(padding) {
        let other = other.as_array();
        for axis in 0..2 {
            let cross = 1 - axis;
            let end = cross + 2;
            // Compare the full padding against the gap without clipping either edge.
            if u64::from(bounds[end]) + u64::from(own[end]) + u64::from(pad[cross])
                <= u64::from(other[cross])
                || u64::from(other[end]) + u64::from(pad[end]) + u64::from(own[cross])
                    <= u64::from(bounds[cross])
            {
                continue;
            }
            if let Some(gap) = bounds[axis].checked_sub(other[axis + 2]) {
                safe[axis] = safe[axis].min(gap.saturating_sub(1).div_ceil(2));
            }
            if let Some(gap) = other[axis].checked_sub(bounds[axis + 2]) {
                safe[axis + 2] = safe[axis + 2].min(gap.saturating_sub(1) / 2);
            }
        }
    }
    safe
}

/// Largest corner radius that keeps logical pane corners inside the rounded card.
pub fn corner_safe_radius(outer: [f32; 4], content: [f32; 4]) -> f32 {
    if !outer.into_iter().chain(content).all(f32::is_finite) {
        return 0.;
    }
    let pad = |a, b| {
        (f64::from(content[a]) - f64::from(outer[a]))
            .min(f64::from(outer[b]) - f64::from(content[b]))
            .max(0.)
    };
    let (x, y) = (pad(0usize, 2usize), pad(1, 3));
    (x + y + (2. * x * y).sqrt()).min(f64::from(f32::MAX)) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facing_padding_splits_odd_separator_gaps_while_preserving_gutter() {
        // Vertical split with a 19 px separator and 6 px gutter leaves 13 px:
        // upper bottom gets 6 px and lower top gets 7 px.
        let upper = EdgeRect {
            left: 14,
            top: 15,
            right: 50,
            bottom: 34,
        };
        let lower = EdgeRect {
            top: 53,
            bottom: 72,
            ..upper
        };
        let panes = [upper, lower];
        let up_pad = facing_padding(upper, &panes, 6, 6, [9, 19]);
        let low_pad = facing_padding(lower, &panes, 6, 6, [9, 19]);
        assert_eq!(up_pad, [6, 6, 6, 6]);
        assert_eq!(low_pad, [6, 7, 6, 6]);
        assert_eq!((lower.top - low_pad[1]) - (upper.bottom + up_pad[3]), 6);
    }

    #[test]
    fn separated_padding_prevents_diagonal_cards_from_touching() {
        let panes = [
            EdgeRect {
                left: 10,
                top: 10,
                right: 30,
                bottom: 30,
            },
            EdgeRect {
                left: 33,
                top: 33,
                right: 53,
                bottom: 53,
            },
        ];
        let padding = [[6, 6, 6, 6], [6, 6, 6, 6]];
        let first = separated_padding(0, &panes, &padding);
        let second = separated_padding(1, &panes, &padding);
        assert_eq!(first[2], 1);
        assert_eq!(second[0], 1);
        assert!(panes[0].right + first[2] < panes[1].left - second[0]);
    }

    #[test]
    fn corner_safe_radius_matches_exact_padding_envelope() {
        let outer = [8., 9., 56., 78.];
        let content = [14., 15., 50., 72.];
        let radius = corner_safe_radius(outer, content);
        let expected = 6. + 6. + (72.0_f32).sqrt();
        assert!((radius - expected).abs() < 1e-5);
    }
}
