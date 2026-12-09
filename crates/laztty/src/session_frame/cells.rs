use super::bounds::{BoundedText, BoundedVec};
use super::{MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES};
use anyhow::{Context, Result, ensure};
use laztty_core::{Cell, Rgb, Underline};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
};

const MAX_GLYPH_BYTES: usize = 16 << 10;
const INDEX_BITS: u32 = 20;
const REPEAT_UNIT: u64 = 1 << INDEX_BITS;
const INDEX_MASK: u64 = REPEAT_UNIT - 1;
const _: () = assert!(MAX_FRAME_CELLS <= REPEAT_UNIT as usize);
const DEFAULT_BACKGROUND: u8 = 1;
const BOLD: u8 = 1 << 1;
const ITALIC: u8 = 1 << 2;
const STRIKEOUT: u8 = 1 << 3;
const WIDE: u8 = 1 << 4;
const WIDE_SPACER: u8 = 1 << 5;
const CELL_FLAGS: u8 = DEFAULT_BACKGROUND | BOLD | ITALIC | STRIKEOUT | WIDE | WIDE_SPACER;

#[derive(Serialize, Deserialize)]
pub(super) struct CellRuns {
    text_bytes: u32,
    // Identical cells, including text and styling, share a dictionary entry.
    dictionary: BoundedVec<CellValue, MAX_FRAME_CELLS>,
    // Low bits hold the dictionary index. The remaining bits hold length minus one.
    runs: BoundedVec<u64, MAX_FRAME_CELLS>,
}

/// Text, foreground RGB, background RGB, flags and underline.
#[derive(Serialize, Deserialize)]
struct CellValue(
    BoundedText<MAX_GLYPH_BYTES>,
    [u8; 3],
    [u8; 3],
    u8,
    Option<Underline>,
);

#[derive(PartialEq, Eq)]
struct CellKey<'a>(&'a Cell);

impl Hash for CellKey<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let cell = self.0;
        cell.text.hash(state);
        // Hash the fixed-width style fields together instead of one byte at a time.
        state.write(&[
            cell.fg.r,
            cell.fg.g,
            cell.fg.b,
            cell.bg.r,
            cell.bg.g,
            cell.bg.b,
            encode_flags(cell),
        ]);
        cell.underline.hash(state);
    }
}

impl CellRuns {
    pub(super) fn encode<'a>(
        cells: impl Iterator<Item = &'a Cell>,
        expected: usize,
    ) -> Result<Self> {
        let mut ids = HashMap::new();
        let mut dictionary = Vec::new();
        let mut runs = Vec::<u64>::new();
        let mut previous = None;
        let mut count = 0;
        let mut text_bytes = 0;
        for cell in cells {
            count += 1;
            ensure!(count <= expected, "too many terminal cells");
            ensure!(
                cell.text.len() <= MAX_GLYPH_BYTES,
                "terminal glyph exceeds wire limit"
            );
            text_bytes += cell.text.len();
            ensure!(
                text_bytes <= MAX_FRAME_TEXT_BYTES,
                "terminal grid text exceeds wire limit"
            );
            if previous == Some(cell)
                && let Some(run) = runs.last_mut()
            {
                *run += REPEAT_UNIT;
                continue;
            }
            previous = Some(cell);
            let id = *ids.entry(CellKey(cell)).or_insert_with(|| {
                let id = dictionary.len() as u64;
                dictionary.push(CellValue::encode(cell));
                id
            });
            runs.push(id);
        }
        ensure!(count == expected, "terminal frame is missing cells");
        Ok(Self {
            text_bytes: text_bytes as u32,
            dictionary: BoundedVec(dictionary),
            runs: BoundedVec(runs),
        })
    }

    pub(super) fn text_byte_count(&self) -> usize {
        self.text_bytes as usize
    }

    pub(super) fn decode(self, expected: usize) -> Result<Vec<Cell>> {
        let declared_text = self.text_byte_count();
        ensure!(
            declared_text <= MAX_FRAME_TEXT_BYTES,
            "terminal grid text exceeds wire limit"
        );
        ensure!(
            self.dictionary.0.len() <= expected && self.runs.0.len() <= expected,
            "terminal cell table exceeds grid dimensions"
        );
        let mut count = 0usize;
        let mut text_bytes = 0usize;
        for &run in &self.runs.0 {
            let (id, length) = unpack(run)?;
            let CellValue(BoundedText(text), ..) = self
                .dictionary
                .0
                .get(id)
                .context("unknown terminal cell index")?;
            ensure!(
                length <= expected - count,
                "terminal cell run exceeds grid dimensions"
            );
            count += length;
            let bytes = text
                .len()
                .checked_mul(length)
                .context("terminal grid text exceeds wire limit")?;
            ensure!(
                bytes <= declared_text - text_bytes,
                "terminal grid text exceeds wire limit"
            );
            text_bytes += bytes;
        }
        ensure!(count == expected, "terminal frame is missing cells");
        ensure!(
            text_bytes == declared_text,
            "invalid terminal grid text length"
        );
        let dictionary = self
            .dictionary
            .0
            .into_iter()
            .map(CellValue::decode)
            .collect::<Result<Vec<_>>>()?;
        let mut cells = Vec::with_capacity(expected);
        for run in self.runs.0 {
            let (id, length) = unpack(run)?;
            cells.extend((0..length).map(|_| dictionary[id].clone()));
        }
        Ok(cells)
    }
}

fn unpack(run: u64) -> Result<(usize, usize)> {
    let repeat = ((run >> INDEX_BITS) + 1)
        .try_into()
        .context("terminal cell run exceeds wire limit")?;
    Ok(((run & INDEX_MASK) as usize, repeat))
}

impl CellValue {
    fn encode(cell: &Cell) -> Self {
        Self(
            BoundedText(cell.text.clone()),
            [cell.fg.r, cell.fg.g, cell.fg.b],
            [cell.bg.r, cell.bg.g, cell.bg.b],
            encode_flags(cell),
            cell.underline,
        )
    }

    fn decode(self) -> Result<Cell> {
        let Self(BoundedText(text), [fg_r, fg_g, fg_b], [bg_r, bg_g, bg_b], flags, underline) =
            self;
        ensure!(flags & !CELL_FLAGS == 0, "invalid terminal cell flags");
        Ok(Cell {
            text,
            fg: Rgb {
                r: fg_r,
                g: fg_g,
                b: fg_b,
            },
            bg: Rgb {
                r: bg_r,
                g: bg_g,
                b: bg_b,
            },
            default_background: flags & DEFAULT_BACKGROUND != 0,
            bold: flags & BOLD != 0,
            italic: flags & ITALIC != 0,
            underline,
            strikeout: flags & STRIKEOUT != 0,
            wide: flags & WIDE != 0,
            wide_spacer: flags & WIDE_SPACER != 0,
        })
    }
}

fn encode_flags(cell: &Cell) -> u8 {
    (u8::from(cell.default_background) * DEFAULT_BACKGROUND)
        | (u8::from(cell.bold) * BOLD)
        | (u8::from(cell.italic) * ITALIC)
        | (u8::from(cell.strikeout) * STRIKEOUT)
        | (u8::from(cell.wide) * WIDE)
        | (u8::from(cell.wide_spacer) * WIDE_SPACER)
}
