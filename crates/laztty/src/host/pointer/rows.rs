pub(crate) fn drag_scroll(y: i64, pane_top: i64, pane_end: i64, ch: i64) -> i32 {
    let amount = if y < pane_top {
        1 + (pane_top - y - 1) / ch
    } else if y >= pane_end {
        -1 - (y - pane_end) / ch
    } else {
        0
    };
    amount.clamp(-20, 20) as i32
}

pub(crate) fn shifted_row(y: i64, cell_height: u32, displacement: u32) -> i32 {
    (y - i64::from(displacement)).div_euclid(i64::from(cell_height)) as i32
}
