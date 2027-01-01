//! Fixed-column row adaptation. Narrow text and anchored glyphs retain independent shaped rows.
mod history;
use super::{
    GridCursors, RuneFont, Scene, symbols,
    tiles::{self, Tile},
};
use crate::{
    ligatures,
    rune_font::{CellFit, CellRaster, is_night_blue, night_blue_spans_next, private_icon},
};
use laztty_display::{Cell, Rgb};
use rune::{Color, GridRow, Shape, Span};
use std::{
    cell::RefCell,
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
};

pub(super) fn active(cursors: GridCursors<'_>, col: u16, row: u16, index: usize) -> bool {
    cursors.pane.is_none_or(|pane| {
        let [x, y, w, h] = pane.focus.active;
        (col >= x && col - x < w && row >= y && row - y < h)
            || pane.focus.dividers.binary_search(&index).is_ok()
    })
}
pub(super) fn color(rgb: Rgb, active: bool) -> Color {
    let [r, g, b] = crate::background::pane_linear_rgb(rgb, active);
    Color { r, g, b, a: 1. }
}

#[derive(Default)]
pub(super) struct Cache {
    history: history::History,
    narrow: HashMap<u64, CachedRow>,
    pinned: HashMap<u64, CachedRow>,
    boundaries: Vec<u8>,
    candidates: Vec<Range<usize>>,
}

struct CachedRow {
    row: Rc<Row>,
    used: bool,
}

impl CachedRow {
    fn new(row: Row) -> Self {
        Self {
            row: Rc::new(row),
            used: false,
        }
    }
}

pub(super) struct Row {
    pub(super) grid: Rc<GridRow>,
    pub(super) tiles: Vec<Tile>,
    pub(super) drawn: RefCell<Option<tiles::DrawnTiles>>,
}

fn punctuation(cell: &Cell) -> bool {
    cell.text.len() == 1 && cell.text.as_bytes()[0].is_ascii_punctuation()
}

fn pinned(font: &RuneFont, cell: &Cell) -> bool {
    cell.wide
        || cell.wide_spacer
        || !cell.text.is_ascii()
        || cell.text.len() > 1
        || (!punctuation(cell) && font.needs_positioned_cell(cell.bold, cell.italic))
}

impl Cache {
    pub(super) fn update(
        &mut self,
        scene: &mut Scene,
        font: &RuneFont,
        cells: &[Cell],
        cols: u16,
        rows: u16,
        cursors: GridCursors<'_>,
    ) -> bool {
        let reuse = self.history.begin(cells, (cols, rows), cursors);
        self.boundaries.resize(cols.into(), 0);
        let mut changed = false;
        for (row, line) in cells
            .chunks_exact(usize::from(cols))
            .take(usize::from(rows))
            .enumerate()
        {
            let keys = match self.history.lookup(reuse.as_ref(), row as u16) {
                Some(keys) => keys,
                None => self.cache_line(font, line, row as u16, cursors),
            };
            self.history.record(keys);
            let r = self
                .narrow
                .get_mut(&keys.0)
                .expect("current or retained narrow row");
            r.used = true;
            changed |= replace(&mut scene.narrow, row, &r.row);
            let r = self
                .pinned
                .get_mut(&keys.1)
                .expect("current or retained pinned row");
            r.used = true;
            changed |= replace(&mut scene.pinned, row, &r.row);
        }
        changed |= scene.narrow.len() != usize::from(rows);
        scene.narrow.truncate(rows.into());
        scene.pinned.truncate(rows.into());
        // Keep the rows from this frame for the next one, reusing the tables.
        self.narrow.retain(|_, row| std::mem::take(&mut row.used));
        self.pinned.retain(|_, row| std::mem::take(&mut row.used));
        changed
    }

    fn cache_line(
        &mut self,
        font: &RuneFont,
        line: &[Cell],
        row: u16,
        cursors: GridCursors<'_>,
    ) -> (u64, u64) {
        let cols = line.len() as u16;
        let mut narrow = DefaultHasher::new();
        let mut wide = DefaultHasher::new();
        cols.hash(&mut narrow);
        cols.hash(&mut wide);
        let has_eligible_pair = ligatures::enabled_for_row(font.ligatures(), line);
        if has_eligible_pair {
            ligatures::row_boundaries(
                &mut self.boundaries,
                row,
                cursors.caret,
                cursors.selection,
                cursors.inactive,
                cursors.extra,
            );
        }
        for (col, c) in line.iter().enumerate() {
            if has_eligible_pair
                && ligatures::eligible(c)
                && ((col > 0 && ligatures::eligible(&line[col - 1]))
                    || line.get(col + 1).is_some_and(ligatures::eligible))
            {
                (col, self.boundaries[col]).hash(&mut narrow);
            }
            if c.text.is_empty() || c.text == " " || c.wide_spacer {
                continue;
            }
            let owner = if pinned(font, c) {
                &mut wide
            } else {
                &mut narrow
            };
            col.hash(owner);
            c.text.hash(owner);
            // Batch the consecutive RGB and style bytes in their hash order.
            owner.write(&[
                c.fg.r,
                c.fg.g,
                c.fg.b,
                u8::from(c.bold),
                u8::from(c.italic),
                u8::from(c.wide),
            ]);
            if is_night_blue(&c.text) {
                night_blue_spans_next(c, line.get(col + 1)).hash(owner);
            }
            if c.text
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_punctuation)
            {
                owner.write(&[c.bg.r, c.bg.g, c.bg.b, u8::from(c.default_background)]);
                c.underline.hash(owner);
                c.strikeout.hash(owner);
            }
        }
        let key = (narrow.finish(), wide.finish());
        self.narrow.entry(key.0).or_insert_with(|| {
            if has_eligible_pair {
                ligatures::candidates_into(
                    line,
                    &self.boundaries,
                    font.cell_size().0,
                    &mut self.candidates,
                );
            } else {
                self.candidates.clear();
            }
            CachedRow::new(narrow_row(font, line, &self.candidates))
        });

        self.pinned
            .entry(key.1)
            .or_insert_with(|| CachedRow::new(pinned_row(font, line)));
        key
    }
}

fn replace(rows: &mut Vec<Rc<Row>>, index: usize, row: &Rc<Row>) -> bool {
    if let Some(old) = rows.get_mut(index) {
        if Rc::ptr_eq(old, row) {
            return false;
        }
        *old = Rc::clone(row);
    } else {
        rows.push(Rc::clone(row));
    }
    true
}

fn narrow_row(font: &RuneFont, cells: &[Cell], candidates: &[Range<usize>]) -> Row {
    let style = font.style(false, false);
    let mut line = String::with_capacity(cells.len());
    let mut spans: Vec<Span> = Vec::new();
    let mut last = None;
    let mut anchored = Vec::new();
    let mut tiles = Vec::new();
    let mut eligible = candidates.iter().cloned().peekable();
    let mut end = 0;
    for (col, cell) in cells.iter().enumerate() {
        if col >= end && punctuation(cell) && !pinned(font, cell) {
            end = if eligible.peek().is_some_and(|r| r.start == col) {
                eligible.next().unwrap().end
            } else {
                col + 1
            };
            let columns = (end - col) as u16;
            let text = if columns == 1 {
                cell.text.to_string()
            } else {
                cells[col..end]
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<String>()
            };
            let color = color(cell.fg, true);
            let style = if columns > 1 {
                font.ligature_style(cell.bold, cell.italic)
            } else {
                font.style(cell.bold, cell.italic)
            };
            if let Some(fit) = font.fit(&text, columns, style, cell.bold) {
                tiles.push(Tile {
                    col: col as u16,
                    columns,
                    text,
                    fit,
                    color,
                });
            } else {
                anchored.push((col as u16, columns, text, style, color));
            }
        }
        if col < end || pinned(font, cell) || cell.text.is_empty() || cell.text == " " {
            line.push(' ');
            continue;
        }
        if let Some(fit) = font.fit(&cell.text, 1, font.style(cell.bold, cell.italic), cell.bold) {
            tiles.push(Tile {
                col: col as u16,
                columns: 1,
                text: cell.text.to_string(),
                fit,
                color: color(cell.fg, true),
            });
            line.push(' ');
            continue;
        }
        line.push_str(&cell.text);
        let style_key = (cell.fg, cell.bold, cell.italic);
        if last == Some(style_key) {
            spans.last_mut().unwrap().end = line.len() as u32;
        } else {
            let mut span = Span::new(col, line.len()).color(color(cell.fg, true));
            if cell.bold {
                span = span.weight(font.style(true, false).weight);
            }
            if cell.italic {
                span = span.italic();
            }
            spans.push(span);
            last = Some(style_key);
        }
    }
    let mut r = GridRow::new(line, spans, style).byte_order(true);
    for (c, w, text, style, color) in anchored {
        r = r.cell(c, w, text, style, color);
    }
    Row {
        grid: Rc::new(r),
        tiles,
        drawn: RefCell::new(None),
    }
}

fn pinned_row(font: &RuneFont, cells: &[Cell]) -> Row {
    let r = GridRow::new("", Vec::new(), font.style(false, false)).byte_order(true);
    let mut shape = Shape::new();
    let mut tiles = Vec::new();
    for (col, c) in cells
        .iter()
        .enumerate()
        .filter(|(_, c)| pinned(font, c) && !c.wide_spacer && !c.text.is_empty() && c.text != " ")
    {
        let tint = color(c.fg, true);
        if !symbols::add_symbol(&mut shape, &c.text, col as u16, font.cell_size(), tint) {
            let icon = private_icon(&c.text);
            let columns =
                1 + u16::from(c.wide || icon || night_blue_spans_next(c, cells.get(col + 1)));
            let style = if icon {
                font.symbol_style(c.bold, c.italic)
            } else {
                font.cell_style(&c.text, c.bold, c.italic, columns)
            };
            let fit = font
                .fit(&c.text, columns, style, c.bold)
                .unwrap_or(CellFit {
                    style,
                    offset: [0.; 2],
                    raster: CellRaster::Glyph { stroke: 0. },
                });
            tiles.push(Tile {
                col: col as u16,
                columns,
                text: c.text.to_string(),
                fit,
                color: tint,
            });
        }
    }
    Row {
        grid: Rc::new(r.shape(shape)),
        tiles,
        drawn: RefCell::new(None),
    }
}
