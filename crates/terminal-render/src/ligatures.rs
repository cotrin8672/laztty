//! Row boundaries around the existing font provider's contextual run shaping.
use laztty_core::{Cell, Cursor, ExtraCursor, Rgb};
use std::ops::{Range, RangeInclusive};

const SELECTED: u8 = 1;
const CARET: u8 = 2;

pub(crate) fn row_boundaries(
    cols: u16,
    row: u16,
    caret: Option<(u16, u16)>,
    selection: &[RangeInclusive<usize>],
    inactive: &[(Cursor, Rgb)],
    extra: &[ExtraCursor],
) -> Vec<u8> {
    let mut boundaries = vec![0; usize::from(cols)];
    let start = usize::from(row) * usize::from(cols);
    let end = start + usize::from(cols);
    for range in selection {
        let first = (*range.start()).max(start);
        let last = range.end().saturating_add(1).min(end);
        if first < last {
            boundaries[first - start..last - start].fill(SELECTED);
        }
    }
    let mut protect = |col, caret_row| {
        if row == caret_row
            && let Some(boundary) = boundaries.get_mut(usize::from(col))
        {
            *boundary |= CARET;
        }
    };
    if let Some((col, row)) = caret {
        protect(col, row);
    }
    for &(cursor, _) in inactive {
        protect(cursor.col, cursor.row);
    }
    for cursor in extra {
        protect(cursor.col, cursor.row);
    }
    boundaries
}

fn eligible(cell: &Cell) -> bool {
    !cell.wide
        && !cell.wide_spacer
        && cell.text.len() == 1
        && cell.text.as_bytes()[0].is_ascii_punctuation()
}

fn same_style(left: &Cell, right: &Cell) -> bool {
    left.fg == right.fg
        && left.bg == right.bg
        && left.default_background == right.default_background
        && left.bold == right.bold
        && left.italic == right.italic
        && left.underline == right.underline
        && left.strikeout == right.strikeout
}

/// Character classes only choose candidate runs. The font's GSUB tables decide
/// which runs contain ligatures; no operator or glyph substitution table lives here.
pub(crate) fn candidates(cells: &[Cell], boundaries: &[u8], cell_width: u32) -> Vec<Range<usize>> {
    let limit = (1024 / cell_width.max(1)).min(64) as usize;
    if limit < 2 {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut start = 0;
    while start < cells.len() {
        if !eligible(&cells[start]) || boundaries[start] & CARET != 0 {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < cells.len()
            && end - start < limit
            && eligible(&cells[end])
            && boundaries[end] == boundaries[start]
            && same_style(&cells[start], &cells[end])
        {
            end += 1;
        }
        if end - start >= 2 {
            result.push(start..end);
        }
        start = end;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cells(text: &str) -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                text: ch.to_string(),
                fg: Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                },
                bg: Rgb { r: 0, g: 0, b: 0 },
                default_background: true,
                bold: false,
                italic: false,
                underline: None,
                strikeout: false,
                wide: false,
                wide_spacer: false,
            })
            .collect()
    }

    #[test]
    fn contextual_candidates_preserve_all_non_operator_paths() {
        let cells = cells("a=> != === 日\u{e0b9}😀");
        assert_eq!(
            candidates(&cells, &vec![0; cells.len()], 9),
            vec![1..3, 4..6, 7..10]
        );
    }

    #[test]
    fn caret_selection_and_partial_color_boundaries_split_runs() {
        let mut cells = cells("=>");
        assert_eq!(candidates(&cells, &[0, 0], 9).len(), 1);
        assert!(candidates(&cells, &[0, CARET], 9).is_empty());
        assert!(candidates(&cells, &[0, SELECTED], 9).is_empty());
        assert_eq!(candidates(&cells, &[SELECTED, SELECTED], 9).len(), 1);
        cells[1].fg.r = 1;
        assert!(candidates(&cells, &[0, 0], 9).is_empty());
    }

    #[test]
    fn row_selection_intersection_and_logical_carets_are_stable_when_hidden() {
        let cursor = Cursor {
            col: 4,
            row: 1,
            shape: laztty_core::CursorShape::Beam,
            blinking: false,
        };
        let selection = std::iter::once(6..=7).collect::<Vec<_>>();
        assert_eq!(
            row_boundaries(
                5,
                1,
                Some((3, 1)),
                &selection,
                &[(cursor, Rgb { r: 0, g: 0, b: 0 })],
                &[]
            ),
            vec![0, 1, 1, 2, 2]
        );
        assert_eq!(
            row_boundaries(5, 0, Some((3, 1)), &selection, &[], &[]),
            vec![0; 5]
        );
    }

    #[test]
    fn runs_are_bounded_by_atlas_pixels_and_cell_count() {
        let cells = cells(&"=".repeat(130));
        assert!(
            candidates(&cells, &vec![0; cells.len()], 9)
                .iter()
                .all(|run| run.len() <= 64)
        );
        assert!(
            candidates(&cells, &vec![0; cells.len()], 300)
                .iter()
                .all(|run| run.len() <= 3)
        );
        assert!(candidates(&cells, &vec![0; cells.len()], 600).is_empty());
    }
}
