/// Pixel origin of a terminal grid and the right/bottom limits of its viewport.
#[derive(Clone, Copy, PartialEq, Eq)]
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
