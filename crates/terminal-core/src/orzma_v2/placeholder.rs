//! Orzma Unicode placement decoding. No native grid or WebView dependencies.

use std::num::NonZeroU32;

pub(crate) const BASE: char = '\u{10eeef}';
pub(super) const MAX_VIRTUAL_COLS: u16 = 297;

mod diacritics;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Colors {
    pub(crate) foreground: u32,
    pub(crate) underline: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Marker {
    pub(crate) content: NonZeroU32,
    pub(crate) placement: Option<NonZeroU32>,
    pub(crate) row: u16,
    pub(crate) col: u16,
    colors: Colors,
}

impl Marker {
    /// Neighbors must be consecutive cells in the same row. Invalid marks
    /// never cause an unrelated resource to appear.
    pub(crate) fn decode(text: &str, colors: Colors, left: Option<Self>) -> Option<Self> {
        let rest = text.strip_prefix(BASE)?;
        let mut values = rest.chars().map(index);
        let row = values.next().transpose().ok()?;
        let col = values.next().transpose().ok()?;
        let high = values
            .next()
            .transpose()
            .ok()?
            .map(u8::try_from)
            .transpose()
            .ok()?;
        if values.next().is_some() || colors.foreground > 0xff_ffff || colors.underline > 0xff_ffff
        {
            return None;
        }
        let left = left.filter(|other| colors == other.colors);
        let next_col = left.and_then(|other| other.col.checked_add(1));
        let inferred = left.is_some_and(|other| {
            row.is_none_or(|row| row == other.row) && col.is_none_or(|col| Some(col) == next_col)
        });
        let left = left.filter(|_| inferred);
        let row = row.or(left.map(|other| other.row)).unwrap_or(0);
        let col = col.or(left.and(next_col)).unwrap_or(0);
        if col >= MAX_VIRTUAL_COLS || row >= MAX_VIRTUAL_COLS {
            return None;
        }
        let hi = high
            .map(u32::from)
            .or(left.map(|other| other.content.get() >> 24))
            .unwrap_or(0);
        Some(Self {
            content: NonZeroU32::new(colors.foreground | (hi << 24))?,
            placement: NonZeroU32::new(colors.underline),
            row,
            col,
            colors,
        })
    }
}

fn index(ch: char) -> Result<u16, ()> {
    diacritics::CODEPOINTS
        .binary_search(&u32::from(ch))
        .ok()
        .and_then(|value| u16::try_from(value).ok())
        .ok_or(())
}

/// All remaining markers must agree on the original page origin.
#[derive(Default, Debug)]
pub(crate) struct Shape {
    origin: Option<(i32, i32)>,
    count: u32,
    ambiguous: bool,
}

impl Shape {
    pub(crate) fn add(&mut self, screen: (i32, i32), marker: Marker) {
        let origin = (
            screen.0 - i32::from(marker.col),
            screen.1 - i32::from(marker.row),
        );
        if self.origin.is_some_and(|old| old != origin) {
            self.ambiguous = true;
        }
        self.origin = Some(origin);
        self.count += 1;
    }

    pub(crate) fn origin(&self) -> Option<(i32, i32)> {
        self.origin.filter(|_| !self.ambiguous)
    }

    pub(crate) fn rectangle(
        &self,
        cols: u16,
        rows: u16,
        preceding: bool,
        size: (u16, u16),
    ) -> Option<(i32, i32)> {
        let (x, y) = self.origin?;
        let right = (x + i32::from(size.0)).min(i32::from(cols));
        let bottom = (y + i32::from(size.1)).min(i32::from(rows));
        let width = u32::try_from(right - x.max(0)).ok()?;
        let height = u32::try_from(bottom - y.max(-i32::from(preceding))).ok()?;
        (!self.ambiguous && width > 0 && height > 0 && width * height == self.count)
            .then_some((x, y))
    }
}

#[cfg(test)]
mod tests;

#[cfg(kani)]
mod kani_proofs_tests;
