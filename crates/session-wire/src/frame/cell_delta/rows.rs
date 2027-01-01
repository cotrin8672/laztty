pub(crate) fn source_row(index: usize, rows: usize, shift: i8) -> Option<usize> {
    index
        .checked_add_signed(isize::from(shift))
        .filter(|&row| row < rows)
}

pub(crate) fn discarded_row(depth: usize, shift: i8) -> Option<usize> {
    match shift {
        1 => Some(0),
        -1 => Some(depth - 1),
        _ => None,
    }
}
