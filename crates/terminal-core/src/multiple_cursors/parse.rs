#![forbid(unsafe_code)]

use super::ColorSpec;
use crate::Rgb;

pub(super) enum CoordTarget {
    Cell(u16, u16),
    Rect {
        rows: std::ops::RangeInclusive<u16>,
        cols: std::ops::RangeInclusive<u16>,
    },
}

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return Some(0);
    }
    let mut value = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    Some(value)
}

pub(super) fn parse_single_u32(group: &[u8]) -> Option<u32> {
    if group.is_empty() || group.contains(&b':') {
        return None;
    }
    parse_u32(group)
}

fn parse_u8(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() {
        return None;
    }
    u8::try_from(parse_u32(bytes)?).ok()
}

pub(super) fn parse_color_spec<'a>(
    mut groups: impl Iterator<Item = &'a [u8]>,
) -> Option<ColorSpec> {
    let Some(first) = groups.next() else {
        return Some(ColorSpec::Default);
    };
    if first.contains(&b':') {
        if groups.next().is_some() {
            return None;
        }
        let parts: Vec<&[u8]> = first.split(|&b| b == b':').collect();
        let space = parse_u32(parts.first().copied()?)?;
        match space {
            0 if parts.len() <= 2 && parts.get(1).is_none_or(|p| parse_u32(p) == Some(0)) => {
                Some(ColorSpec::Default)
            }
            1 if parts.len() == 2 && parse_u32(parts[1]) == Some(0) => {
                Some(ColorSpec::ReverseVideo)
            }
            5 if parts.len() == 2 => Some(ColorSpec::Palette(parse_u8(parts[1])?)),
            2 if parts.len() == 4 => Some(ColorSpec::Rgb(Rgb {
                r: parse_u8(parts[1])?,
                g: parse_u8(parts[2])?,
                b: parse_u8(parts[3])?,
            })),
            2 if parts.len() == 5 => Some(ColorSpec::Rgb(Rgb {
                r: parse_u8(parts[2])?,
                g: parse_u8(parts[3])?,
                b: parse_u8(parts[4])?,
            })),
            _ => None,
        }
    } else {
        let space = parse_u32(first)?;
        match space {
            0 => groups.next().is_none().then_some(ColorSpec::Default),
            1 => groups.next().is_none().then_some(ColorSpec::ReverseVideo),
            5 => {
                let index = parse_u8(groups.next()?)?;
                groups.next().is_none().then_some(ColorSpec::Palette(index))
            }
            2 => {
                let rest: Vec<&[u8]> = groups.collect();
                match rest.as_slice() {
                    [r, g, b] => Some(ColorSpec::Rgb(Rgb {
                        r: parse_u8(r)?,
                        g: parse_u8(g)?,
                        b: parse_u8(b)?,
                    })),
                    [_, r, g, b] => Some(ColorSpec::Rgb(Rgb {
                        r: parse_u8(r)?,
                        g: parse_u8(g)?,
                        b: parse_u8(b)?,
                    })),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

pub(super) fn parse_coord_group(
    group: &[u8],
    (cols, rows): (u16, u16),
    primary_cursor: (u16, u16),
) -> Option<CoordTarget> {
    if group.is_empty() || cols == 0 || rows == 0 {
        return None;
    }
    let parts: Vec<&[u8]> = group.split(|&b| b == b':').collect();
    let coord_type = parse_u32(parts[0])?;
    match coord_type {
        0 if parts.len() == 1 => {
            let (col, row) = primary_cursor;
            (col < cols && row < rows).then_some(CoordTarget::Cell(row, col))
        }
        2 if parts.len() == 3 => {
            let y = parse_u32(parts[1])?;
            let x = parse_u32(parts[2])?;
            if y == 0 || x == 0 || y > u32::from(rows) || x > u32::from(cols) {
                return None;
            }
            Some(CoordTarget::Cell((y - 1) as u16, (x - 1) as u16))
        }
        4 if (1..=5).contains(&parts.len()) => {
            let field = |idx: usize| -> Option<u32> {
                match parts.get(idx) {
                    Some(slice) => parse_u32(slice),
                    None => Some(0),
                }
            };
            let top = field(1)?.max(1);
            let left = field(2)?.max(1);
            let bottom = field(3)?;
            let right = field(4)?;
            let bottom = if bottom == 0 {
                u32::from(rows)
            } else {
                bottom.min(u32::from(rows))
            };
            let right = if right == 0 {
                u32::from(cols)
            } else {
                right.min(u32::from(cols))
            };
            if top > bottom || left > right || top > u32::from(rows) || left > u32::from(cols) {
                return None;
            }
            Some(CoordTarget::Rect {
                rows: (top - 1) as u16..=(bottom - 1) as u16,
                cols: (left - 1) as u16..=(right - 1) as u16,
            })
        }
        _ => None,
    }
}
