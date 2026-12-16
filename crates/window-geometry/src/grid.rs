/// Intersect a translated half-open cell span with the visible grid.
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

/// Pixel origin of a terminal grid and the right/bottom limits of its viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridPlacement {
    pub viewport: (u32, u32),
    pub origin: (i32, i32),
}

impl GridPlacement {
    /// Translate a grid-relative cell, including a preceding history row.
    pub fn cell_pixel(self, (col, row): (i32, i32), (cw, ch): (u32, u32)) -> (i64, i64) {
        (
            i64::from(self.origin.0) + i64::from(col) * i64::from(cw),
            i64::from(self.origin.1) + i64::from(row) * i64::from(ch),
        )
    }

    /// Give a pane its own origin while retaining the enclosing viewport.
    pub fn at_cell(self, (col, row): (u16, u16), cell_size: (u32, u32)) -> Self {
        let (x, y) = self.cell_pixel((col.into(), row.into()), cell_size);
        Self {
            origin: (
                i32::try_from(x).unwrap_or(i32::MAX),
                i32::try_from(y).unwrap_or(i32::MAX),
            ),
            ..self
        }
    }

    pub fn local_pixel(self, (x, y): (i32, i32)) -> (i64, i64) {
        (
            i64::from(x) - i64::from(self.origin.0),
            i64::from(y) - i64::from(self.origin.1),
        )
    }

    pub fn clip_grid(self, (cols, rows): (u16, u16), cell_size: (u32, u32)) -> Option<[u32; 4]> {
        let (x, y) = self.origin;
        let left = i64::from(x).max(0);
        let top = i64::from(y).max(0);
        let (right, bottom) = self.cell_pixel((cols.into(), rows.into()), cell_size);
        let right = right.min(i64::from(self.viewport.0));
        let bottom = bottom.min(i64::from(self.viewport.1));
        (right > left && bottom > top).then(|| {
            [
                left as u32,
                top as u32,
                (right - left) as u32,
                (bottom - top) as u32,
            ]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_pane_grid_has_positive_area_in_window_coordinates() {
        let clip = |origin| {
            GridPlacement {
                origin,
                viewport: (7, 5),
            }
            .clip_grid((3, 2), (2, 2))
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
    fn at_cell_and_local_pixel_round_trip_with_history_rows() {
        let body = GridPlacement {
            origin: (14, 15),
            viewport: (400, 300),
        };
        let pane = body.at_cell((3, 2), (10, 20));
        assert_eq!(pane.origin, (44, 55));
        assert_eq!(pane.viewport, (400, 300));
        let pixel = pane.cell_pixel((2, -1), (10, 20));
        assert_eq!(pixel, (64, 35));
        assert_eq!(pane.local_pixel((64, 35)), (20, -20));
    }

    #[test]
    fn clip_grid_handles_zero_dimensions_and_overflow_origins() {
        let grid = GridPlacement {
            origin: (0, 0),
            viewport: (100, 100),
        };
        assert_eq!(grid.clip_grid((0, 5), (10, 20)), None);
        assert_eq!(grid.clip_grid((5, 0), (10, 20)), None);
        assert_eq!(grid.clip_grid((5, 5), (0, 20)), None);
        assert_eq!(grid.clip_grid((5, 5), (10, 0)), None);

        let huge = GridPlacement {
            origin: (i32::MAX, i32::MAX),
            viewport: (100, 100),
        }
        .at_cell((10, 10), (10, 10));
        assert_eq!(huge.origin, (i32::MAX, i32::MAX));
    }
}
