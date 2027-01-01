#![forbid(unsafe_code)]

use super::Terminal;
use laztty_ghostty::{
    CellWidth, GridSpace, Overscan, PackedCell, RenderCell, RenderRow, RenderSnapshot,
};

/// Owned cells and row metadata from one revision of the active Ghostty
/// screen, available for search and for vi motions that cross many cells.
pub(crate) struct TextHistory {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) scrollback: u32,
    cells: Vec<PackedCell>,
    lines: Vec<Line>,
}

struct Line {
    wrap: bool,
    nondefault_cols: usize,
    special: Vec<SpecialCell>,
}

struct SpecialCell {
    col: usize,
    hidden: bool,
    cluster: Option<Box<str>>,
    sized_span: Option<u8>,
}

pub(crate) struct TextRow<'a> {
    pub(crate) wrap: bool,
    nondefault_cols: usize,
    cells: &'a [PackedCell],
    special: &'a [SpecialCell],
}

pub(crate) struct TextGlyph<'a> {
    pub(crate) base: Option<char>,
    pub(crate) width: CellWidth,
    pub(crate) columns: u8,
    pub(crate) hidden: bool,
    cluster: Option<&'a str>,
}

impl TextHistory {
    pub(super) fn row(&self, y: u32) -> Option<TextRow<'_>> {
        let row = y as usize;
        let line = self.lines.get(row)?;
        let width = usize::from(self.cols);
        let start = row * width;
        Some(TextRow {
            wrap: line.wrap,
            nondefault_cols: line.nondefault_cols,
            cells: &self.cells[start..start + width],
            special: &line.special,
        })
    }

    pub(crate) fn lines(&self) -> impl Iterator<Item = TextRow<'_>> {
        self.cells
            .chunks_exact(usize::from(self.cols))
            .zip(&self.lines)
            .map(|(cells, line)| TextRow {
                cells,
                wrap: line.wrap,
                nondefault_cols: line.nondefault_cols,
                special: &line.special,
            })
    }

    pub(crate) fn text_for_hit(&self, (first, last): (i64, i64)) -> String {
        let cols = i64::from(self.cols);
        let first_row = first.div_euclid(cols) + i64::from(self.scrollback);
        let last_row = last.div_euclid(cols) + i64::from(self.scrollback);
        let mut text = String::new();
        for y in first_row..=last_row {
            let Some(row) = u32::try_from(y).ok().and_then(|y| self.row(y)) else {
                break;
            };
            let index = (y - i64::from(self.scrollback)) * cols;
            for cell in row
                .cells()
                .skip(usize::try_from((first - index).max(0)).unwrap_or(0))
                .take(usize::try_from(last - first.max(index) + 1).unwrap_or(0))
                .filter(|cell| !cell.spacer())
            {
                cell.append_to(&mut text);
            }
        }
        text
    }
}

impl<'a> TextRow<'a> {
    pub(super) fn cell(&self, col: u16) -> Option<TextGlyph<'a>> {
        let col = usize::from(col);
        let raw = *self.cells.get(col)?;
        let special = self
            .special
            .binary_search_by_key(&col, |cell| cell.col)
            .ok()
            .map(|index| &self.special[index]);
        Some(TextGlyph::from_packed(raw, special))
    }

    pub(crate) fn cells(self) -> impl Iterator<Item = TextGlyph<'a>> {
        let mut special = self.special.iter().peekable();
        self.cells.iter().enumerate().map(move |(col, &raw)| {
            let cell = if special.peek().is_some_and(|cell| cell.col == col) {
                special.next()
            } else {
                None
            };
            TextGlyph::from_packed(raw, cell)
        })
    }

    pub(crate) fn search_cells(mut self, continues: bool) -> impl Iterator<Item = TextGlyph<'a>> {
        if !continues {
            self.cells = &self.cells[..self.nondefault_cols];
        }
        self.cells()
    }
}

impl<'a> TextGlyph<'a> {
    pub(super) fn captured(
        codepoint: u32,
        width: CellWidth,
        hidden: bool,
        cluster: Option<&'a str>,
    ) -> Self {
        Self {
            base: char::from_u32(codepoint).filter(|&ch| ch != '\0'),
            width,
            columns: if width == CellWidth::Wide { 2 } else { 1 },
            hidden,
            cluster,
        }
    }

    fn from_packed(raw: PackedCell, special: Option<&'a SpecialCell>) -> Self {
        let span = special.and_then(|cell| cell.sized_span);
        let cluster = special.and_then(|cell| cell.cluster.as_deref());
        let width = if span == Some(0) {
            CellWidth::SpacerTail
        } else {
            raw.width()
        };
        Self {
            base: cluster
                .and_then(|text| text.chars().next())
                .or_else(|| char::from_u32(raw.codepoint()))
                .filter(|&ch| ch != '\0'),
            width,
            columns: span.unwrap_or(if width == CellWidth::Wide { 2 } else { 1 }),
            hidden: special.is_some_and(|cell| cell.hidden),
            cluster,
        }
    }

    pub(crate) fn spacer(&self) -> bool {
        matches!(self.width, CellWidth::SpacerHead | CellWidth::SpacerTail)
    }

    pub(crate) fn occupied(&self) -> bool {
        self.base.is_some() || self.width != CellWidth::Narrow || self.columns > 1
    }

    pub(super) fn has_cluster(&self) -> bool {
        self.cluster.is_some()
    }

    pub(crate) fn append_to(&self, text: &mut String) {
        if let Some(cluster) = self.cluster {
            text.push_str(cluster);
        } else {
            text.push(self.base.filter(|_| !self.hidden).unwrap_or(' '));
        }
    }
}

impl Terminal {
    /// Recent physical lines are already on screen at the bottom. Use the
    /// full capture for sized text, whose grid references are screen-relative.
    pub(crate) fn recent_capture(&mut self, lines: Option<u32>) -> Option<super::SearchCapture> {
        let (cols, rows) = self.native.grid_size();
        if lines.is_none_or(|n| (1..=u32::from(rows)).contains(&n))
            && !self.native.alternate()
            && !self.used_text_sizing()
            && self.scroll_offset() == 0
        {
            let padding = self.native.plain_padding_word();
            if let Some(history) = self.native.with_render_snapshot(None, |snapshot| {
                capture_text_history(self, snapshot, cols, rows, 0, padding)
            }) {
                return Some(super::SearchCapture::Rendered(history));
            }
        }
        self.search_capture()
    }

    pub(crate) fn text_history(&self) -> Option<TextHistory> {
        let scrollbar = self.native.scrollbar();
        let scrollback = scrollbar.total.checked_sub(scrollbar.len)?;
        let overscan = Overscan {
            above: scrollbar.offset.try_into().ok()?,
            below: scrollback.checked_sub(scrollbar.offset)?.try_into().ok()?,
        };
        // This render state is also used for the viewport. Reusing it keeps
        // Ghostty's consumed dirty rows in one place. Restoring zero overscan
        // forces the next viewport update to rebuild its visible rows.
        let (cols, rows) = self.native.grid_size();
        let padding = self.native.plain_padding_word();
        self.native
            .with_render_snapshot(Some(overscan), |snapshot| {
                capture_text_history(self, snapshot, cols, rows, scrollback as u32, padding)
            })
    }
}

fn capture_text_history(
    terminal: &Terminal,
    snapshot: &mut RenderSnapshot<'_>,
    cols: u16,
    rows: u16,
    scrollback: u32,
    padding: Option<PackedCell>,
) -> Option<TextHistory> {
    let row_count = rows as usize + scrollback as usize;
    let mut history = TextHistory {
        cols,
        rows,
        scrollback,
        cells: Vec::with_capacity(usize::from(cols) * row_count),
        lines: Vec::with_capacity(row_count),
    };
    let mut iterator = snapshot.rows()?;
    let mut cluster_buffer = String::new();
    let text_sizing_used = terminal.used_text_sizing();
    while let Some(mut row) = iterator.next_row() {
        let raw = row.raw()?;
        let start = history.cells.len();
        history.cells.extend(row.raw_cells(cols)?);
        let cells = &history.cells[start..];
        let (styled, graphemes, wrap) = (raw.styled()?, raw.grapheme()?, raw.wrap()?);
        let nondefault_cols = padding.map_or(cells.len(), |padding| {
            cells
                .iter()
                .rposition(|&cell| cell != padding)
                .map_or(0, |last| last + 1)
        });
        let mut special = if styled || graphemes {
            read_special_cells(
                &mut row,
                &cells[..nondefault_cols],
                styled,
                graphemes,
                &mut cluster_buffer,
            )?
        } else {
            Vec::new()
        };
        if text_sizing_used && raw.has_sized_text() {
            let y = history.lines.len() as u32;
            for col in 0..nondefault_cols {
                let Some(reference) = terminal.native.grid_ref(GridSpace::Screen, col as u16, y)
                else {
                    continue;
                };
                let Some(sized) = reference.sized_text() else {
                    continue;
                };
                let hidden = reference.style().invisible();
                let value = SpecialCell {
                    col,
                    hidden,
                    cluster: (sized.text_span > 0 && !hidden).then(|| sized.text.into()),
                    sized_span: Some(sized.text_span),
                };
                match special.binary_search_by_key(&col, |cell| cell.col) {
                    Ok(index) => special[index] = value,
                    Err(index) => special.insert(index, value),
                }
            }
        }
        history.lines.push(Line {
            wrap,
            nondefault_cols,
            special,
        });
    }
    (history.lines.len() == row_count).then_some(history)
}

fn read_special_cells(
    row: &mut RenderRow<'_>,
    cells: &[PackedCell],
    styled: bool,
    graphemes: bool,
    buffer: &mut String,
) -> Option<Vec<SpecialCell>> {
    let mut iterator = row.cells()?;
    let mut special = Vec::new();
    // Style IDs are local to the native page. Reuse a decision only within this row.
    let mut last_style = None;
    for (col, &raw) in cells.iter().enumerate() {
        let style = styled.then(|| raw.style_id()).flatten();
        let cluster = graphemes && raw.has_cluster();
        let hidden = if let Some(id) = style {
            if let Some((previous, hidden)) = last_style
                && previous == id
            {
                hidden
            } else {
                let hidden = iterator.select(col as u16)?.style()?.invisible();
                last_style = Some((id, hidden));
                hidden
            }
        } else {
            false
        };
        let cluster = if cluster && !hidden {
            Some(history_cluster(&iterator.select(col as u16)?, buffer)?)
        } else {
            None
        };
        if hidden || cluster.is_some() {
            special.push(SpecialCell {
                col,
                hidden,
                cluster,
                sized_span: None,
            });
        }
    }
    Some(special)
}

fn history_cluster(cell: &RenderCell<'_>, buffer: &mut String) -> Option<Box<str>> {
    cell.graphemes(buffer)?;
    Some(Box::from(buffer.as_str()))
}
