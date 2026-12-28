use super::bounds::{BoundedText, BoundedVec};
use super::{MAX_FRAME_CELLS, MAX_FRAME_TEXT_BYTES};
use anyhow::{Context, Result, ensure};
use laztty_display::{Cell, Rgb, SmolStr, Underline, UnderlineStyle};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error as DeError, Visitor},
};
use std::{
    collections::HashMap,
    fmt,
    hash::{Hash, Hasher},
    mem::size_of,
    sync::Arc,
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

/// An immutable cell table with the same JSON representation as CellRuns.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CellTable(Arc<CellRuns>);

impl Serialize for CellTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            return self.0.serialize(serializer);
        }
        let packed = self.0.pack_binary();
        serializer.serialize_bytes(&packed)
    }
}

impl<'de> Deserialize<'de> for CellTable {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            return CellRuns::deserialize(deserializer).map(|runs| Self(Arc::new(runs)));
        }
        struct PackedVisitor;
        impl<'de> Visitor<'de> for PackedVisitor {
            type Value = CellTable;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("packed binary terminal cell table")
            }

            fn visit_bytes<E: DeError>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                CellRuns::unpack_binary(bytes)
                    .map(|runs| CellTable(Arc::new(runs)))
                    .map_err(DeError::custom)
            }

            fn visit_byte_buf<E: DeError>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
                self.visit_bytes(&bytes)
            }
        }
        deserializer.deserialize_byte_buf(PackedVisitor)
    }
}

impl CellTable {
    pub(super) fn encode<'a>(
        cells: impl Iterator<Item = &'a Cell>,
        expected: usize,
    ) -> Result<Self> {
        CellRuns::encode(cells, expected).map(|runs| Self(Arc::new(runs)))
    }

    pub(super) fn decode(&self, expected: usize) -> Result<Vec<Cell>> {
        self.0.decode(expected)
    }

    pub(super) fn text_byte_count(&self) -> usize {
        self.0.text_byte_count()
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        let runs = &self.0;
        size_of::<CellRuns>()
            + runs.dictionary.0.capacity() * size_of::<CellValue>()
            + runs.runs.0.capacity() * size_of::<u64>()
            + runs
                .dictionary
                .0
                .iter()
                .map(CellValue::text_capacity)
                .sum::<usize>()
    }

    pub(super) fn shares_runs(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct CellRuns {
    text_bytes: u32,
    // Identical cells, including text and styling, share a dictionary entry.
    dictionary: BoundedVec<CellValue, MAX_FRAME_CELLS>,
    // Low bits hold the dictionary index. The remaining bits hold length minus one.
    runs: BoundedVec<u64, MAX_FRAME_CELLS>,
}

/// Text, foreground RGB, background RGB, flags and underline.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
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

// A direct-mapped hint for repeated glyphs. A slot collision must never
// change dictionary order or merge cells with different attributes.
const CACHE_SLOTS: usize = 512;
const CACHE_MASK: usize = CACHE_SLOTS - 1;
const SAMPLE: usize = 128;

#[inline]
fn cache_slot(cell: &Cell) -> usize {
    let (b0, b1) = match cell.text.as_bytes() {
        [b1] => (0, *b1),
        [.., b0, b1] => (*b0, *b1),
        [] => (0, 0),
    };
    let upper = u64::from(u32::from_le_bytes([b0, cell.fg.r, cell.fg.g, cell.fg.b]));
    let mix = (upper.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 55) as usize;
    (mix ^ usize::from(b1)) & CACHE_MASK
}

impl CellRuns {
    pub(super) fn encode<'a>(
        cells: impl Iterator<Item = &'a Cell>,
        expected: usize,
    ) -> Result<Self> {
        let mut ids = HashMap::new();
        let mut dictionary = Vec::new();
        let mut runs = Vec::<u64>::new();
        let mut hot: Vec<Option<(&Cell, u64)>> = Vec::new();
        let mut hits = 0;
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
            // Sample runs, not cells: long blank runs bypass the dictionary.
            // Avoid allocating for short patches and high-cardinality grids.
            if runs.len() == SAMPLE && expected - count >= 2 * SAMPLE && ids.len() <= SAMPLE * 3 / 4
            {
                hot.resize(CACHE_SLOTS, None);
            }
            let slot = if hot.is_empty() {
                None
            } else {
                if runs.len().is_multiple_of(SAMPLE) && runs.len() > SAMPLE {
                    if hits < SAMPLE / 8 {
                        hot.clear();
                    }
                    hits = 0;
                }
                hot.get_mut(cache_slot(cell))
            };
            if let Some(Some((cached, id))) = slot.as_deref()
                && *cached == cell
            {
                hits += 1;
                runs.push(*id);
                continue;
            }
            let id = *ids.entry(CellKey(cell)).or_insert_with(|| {
                let id = dictionary.len() as u64;
                dictionary.push(CellValue::encode(cell));
                id
            });
            if let Some(slot) = slot {
                *slot = Some((cell, id));
            }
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

    fn decode(&self, expected: usize) -> Result<Vec<Cell>> {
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
        for entry in &self.dictionary.0 {
            ensure!(entry.3 & !CELL_FLAGS == 0, "invalid terminal cell flags");
        }
        let mut cells = Vec::with_capacity(expected);
        for &run in &self.runs.0 {
            let (id, length) = unpack(run)?;
            cells.extend(std::iter::repeat_n(self.dictionary.0[id].cell(), length));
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
            BoundedText(cell.text.as_str().to_owned()),
            [cell.fg.r, cell.fg.g, cell.fg.b],
            [cell.bg.r, cell.bg.g, cell.bg.b],
            encode_flags(cell),
            cell.underline,
        )
    }

    fn text_capacity(&self) -> usize {
        let Self(BoundedText(text), ..) = self;
        text.capacity()
    }

    fn cell(&self) -> Cell {
        let Self(BoundedText(text), [fg_r, fg_g, fg_b], [bg_r, bg_g, bg_b], flags, underline) =
            self;
        Cell {
            text: SmolStr::new(text),
            fg: Rgb {
                r: *fg_r,
                g: *fg_g,
                b: *fg_b,
            },
            bg: Rgb {
                r: *bg_r,
                g: *bg_g,
                b: *bg_b,
            },
            default_background: flags & DEFAULT_BACKGROUND != 0,
            bold: flags & BOLD != 0,
            italic: flags & ITALIC != 0,
            underline: *underline,
            strikeout: flags & STRIKEOUT != 0,
            wide: flags & WIDE != 0,
            wide_spacer: flags & WIDE_SPACER != 0,
        }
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

impl CellRuns {
    fn pack_binary(&self) -> Vec<u8> {
        // Reserve typical compact size: dict entries ~16B + ~2B per run.
        let mut out = Vec::with_capacity(16 + self.dictionary.0.len() * 16 + self.runs.0.len() * 2);
        push_varint(&mut out, u64::from(self.text_bytes));
        push_varint(&mut out, self.dictionary.0.len() as u64);
        for CellValue(BoundedText(text), fg, bg, flags, underline) in &self.dictionary.0 {
            push_varint(&mut out, text.len() as u64);
            out.extend_from_slice(text.as_bytes());
            out.extend_from_slice(fg);
            out.extend_from_slice(bg);
            out.push(*flags);
            match underline {
                None => out.push(0),
                Some(u) => {
                    let style_code = match u.style {
                        UnderlineStyle::Single => 1u8,
                        UnderlineStyle::Double => 2,
                        UnderlineStyle::Curly => 3,
                        UnderlineStyle::Dotted => 4,
                        UnderlineStyle::Dashed => 5,
                    };
                    match u.color {
                        None => out.push(style_code),
                        Some(Rgb { r, g, b }) => {
                            out.push(style_code + 5);
                            out.extend_from_slice(&[r, g, b]);
                        }
                    }
                }
            }
        }
        push_varint(&mut out, self.runs.0.len() as u64);
        for &run in &self.runs.0 {
            push_varint(&mut out, run);
        }
        out
    }

    fn unpack_binary(mut bytes: &[u8]) -> Result<Self> {
        let text_bytes: u32 = take_varint(&mut bytes)?
            .try_into()
            .context("invalid terminal text byte count")?;
        ensure!(
            text_bytes as usize <= MAX_FRAME_TEXT_BYTES,
            "terminal grid text exceeds wire limit"
        );
        let dict_len: usize = take_varint(&mut bytes)?
            .try_into()
            .context("invalid terminal cell dictionary length")?;
        // Each entry takes >= 9 bytes (varint len + 3 fg + 3 bg + flags + underline tag).
        ensure!(
            dict_len <= MAX_FRAME_CELLS && dict_len.saturating_mul(9) <= bytes.len(),
            "terminal cell table exceeds wire limit"
        );
        let mut dictionary = Vec::with_capacity(dict_len);
        for _ in 0..dict_len {
            let text_len: usize = take_varint(&mut bytes)?
                .try_into()
                .context("invalid terminal glyph length")?;
            ensure!(
                text_len <= MAX_GLYPH_BYTES && text_len <= bytes.len(),
                "terminal glyph exceeds wire limit"
            );
            let (raw_text, rest) = bytes.split_at(text_len);
            bytes = rest;
            let text = std::str::from_utf8(raw_text)
                .context("terminal glyph is not valid UTF-8")?
                .to_owned();
            ensure!(bytes.len() >= 8, "truncated terminal cell dictionary entry");
            let fg = [bytes[0], bytes[1], bytes[2]];
            let bg = [bytes[3], bytes[4], bytes[5]];
            let flags = bytes[6];
            let underline_tag = bytes[7];
            bytes = &bytes[8..];
            ensure!(flags & !CELL_FLAGS == 0, "invalid terminal cell flags");
            let underline = match underline_tag {
                0 => None,
                1..=5 => Some(Underline {
                    style: decode_underline_style(underline_tag)?,
                    color: None,
                }),
                6..=10 => {
                    ensure!(bytes.len() >= 3, "truncated terminal underline color");
                    let color = Rgb {
                        r: bytes[0],
                        g: bytes[1],
                        b: bytes[2],
                    };
                    bytes = &bytes[3..];
                    Some(Underline {
                        style: decode_underline_style(underline_tag - 5)?,
                        color: Some(color),
                    })
                }
                _ => anyhow::bail!("invalid terminal underline tag"),
            };
            dictionary.push(CellValue(BoundedText(text), fg, bg, flags, underline));
        }
        let runs_len: usize = take_varint(&mut bytes)?
            .try_into()
            .context("invalid terminal cell run count")?;
        ensure!(
            runs_len <= MAX_FRAME_CELLS && runs_len <= bytes.len(),
            "terminal cell runs exceed wire limit"
        );
        let mut runs = Vec::with_capacity(runs_len);
        for _ in 0..runs_len {
            runs.push(take_varint(&mut bytes)?);
        }
        ensure!(
            bytes.is_empty(),
            "trailing bytes in binary terminal cell table"
        );
        Ok(Self {
            text_bytes,
            dictionary: BoundedVec(dictionary),
            runs: BoundedVec(runs),
        })
    }
}

fn decode_underline_style(tag: u8) -> Result<UnderlineStyle> {
    match tag {
        1 => Ok(UnderlineStyle::Single),
        2 => Ok(UnderlineStyle::Double),
        3 => Ok(UnderlineStyle::Curly),
        4 => Ok(UnderlineStyle::Dotted),
        5 => Ok(UnderlineStyle::Dashed),
        _ => anyhow::bail!("invalid terminal underline style"),
    }
}

#[inline]
fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[inline]
fn take_varint(bytes: &mut &[u8]) -> Result<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for (index, &byte) in bytes.iter().enumerate() {
        let low = u64::from(byte & 0x7F);
        if shift >= 64 || (shift == 63 && low > 1) {
            anyhow::bail!("varint overflow in binary terminal cell table");
        }
        value |= low << shift;
        if byte & 0x80 == 0 {
            *bytes = &bytes[index + 1..];
            return Ok(value);
        }
        shift += 7;
    }
    anyhow::bail!("truncated varint in binary terminal cell table")
}

#[test]
fn repeated_glyphs_and_slot_collisions_keep_first_seen_ids() {
    let mut a = Cell::blank(Rgb { r: 1, g: 2, b: 3 }, Rgb { r: 4, g: 5, b: 6 }, true);
    a.text = "界".into();
    let b = Cell {
        bold: true,
        ..a.clone()
    };
    let c = Cell {
        text: "A".into(),
        ..a.clone()
    };
    assert_eq!(cache_slot(&a), cache_slot(&b));
    let pattern = [a.clone(), c.clone(), c, b];
    let mut cells = Vec::new();
    for _ in 0..256 {
        cells.extend_from_slice(&pattern);
    }
    for i in 0..512 {
        let mut unique = a.clone();
        unique.text = format!("glyph{i}").into();
        cells.push(unique);
    }
    let encoded = CellRuns::encode(cells.iter(), cells.len()).unwrap();
    assert_eq!(encoded.dictionary.0.len(), 515);
    assert_eq!(encoded.runs.0[..768], [0, REPEAT_UNIT + 1, 2].repeat(256));
    assert_eq!(encoded.decode(cells.len()).unwrap(), cells);
}
