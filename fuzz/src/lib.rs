// Compile the renderer's pure grid math on hosts without the Windows renderer.
#[path = "../../crates/terminal-render/src/geometry.rs"]
mod geometry;

use geometry::GridPlacement;

pub fn check_grid_placement(input: &[u8]) {
    let mut bytes = [0; 20];
    if input.len() > bytes.len() {
        return;
    }
    bytes[..input.len()].copy_from_slice(input);
    let [w, h, x, y, cols, rows, cw, ch, pane_col, pane_row] =
        std::array::from_fn(|i| u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]));
    let grid = GridPlacement {
        viewport: (u32::from(w % 8193), u32::from(h % 8193)),
        origin: (i32::from(x as i16), i32::from(y as i16)),
    };
    let (cols, rows) = (cols % 1025, rows % 1025);
    let size = (u32::from(cw % 257), u32::from(ch % 257));

    check_clip(grid, (cols, rows), size);

    let pane_offset = (pane_col % (cols + 1), pane_row % (rows + 1));
    let pane = grid.at_cell(pane_offset, size);
    assert_eq!(pane.viewport, grid.viewport);
    let overscan = pane.cell_pixel((2, -1), size);
    assert_eq!(
        overscan,
        grid.cell_pixel(
            (i32::from(pane_offset.0) + 2, i32::from(pane_offset.1) - 1),
            size,
        ),
    );
    assert_eq!(
        pane.local_pixel((overscan.0 as i32, overscan.1 as i32)),
        (i64::from(size.0) * 2, -i64::from(size.1)),
    );
    check_clip(pane, (cols - pane_offset.0, rows - pane_offset.1), size);
}

fn check_clip(grid: GridPlacement, cells: (u16, u16), size: (u32, u32)) {
    let (left, top) = (i64::from(grid.origin.0), i64::from(grid.origin.1));
    let right = left + i64::from(cells.0) * i64::from(size.0);
    let bottom = top + i64::from(cells.1) * i64::from(size.1);
    let visible_x = |x| (left..right).contains(&x) && (0..i64::from(grid.viewport.0)).contains(&x);
    let visible_y = |y| (top..bottom).contains(&y) && (0..i64::from(grid.viewport.1)).contains(&y);

    match grid.clip_grid(cells, size) {
        Some([x, y, width, height]) => {
            assert!(width > 0 && height > 0);
            let (x, y) = (i64::from(x), i64::from(y));
            let end_x = x + i64::from(width);
            let end_y = y + i64::from(height);
            assert!(visible_x(x) && visible_x(end_x - 1));
            assert!(visible_y(y) && visible_y(end_y - 1));
            assert!(!visible_x(x - 1) && !visible_x(end_x));
            assert!(!visible_y(y - 1) && !visible_y(end_y));
        }
        None => assert!(!(visible_x(left.max(0)) && visible_y(top.max(0)))),
    }
}
