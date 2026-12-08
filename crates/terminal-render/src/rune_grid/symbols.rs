//! Cell-aligned terminal sprites. Rune replays the cached row shape along with its text.
use qwertty_term_sprite::{Metrics, render};
use rune::{Color, Shape};
use std::{cell::RefCell, collections::BTreeMap};

const SYMBOLS: &str = "─━│┃┌┏┐┓└┗┘┛├┣┤┫┬┳┴┻┼╋╭╮╰╯";

pub(crate) fn generated(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| SYMBOLS.contains(c) || ('▁'..='█').contains(&c))
        && chars.next().is_none()
}

#[derive(Clone, Copy)]
struct Run {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    alpha: u8,
}

#[derive(Default)]
struct Sprites {
    size: (u32, u32),
    glyphs: BTreeMap<char, Vec<Run>>,
}

thread_local! {
    static SPRITES: RefCell<Sprites> = RefCell::default();
}

fn with_runs<T>(c: char, size: (u32, u32), f: impl FnOnce(&[Run]) -> T) -> T {
    SPRITES.with_borrow_mut(|cache| {
        if cache.size != size {
            cache.glyphs.clear();
            cache.size = size;
        }
        f(cache.glyphs.entry(c).or_insert_with(|| runs(c, size)))
    })
}

fn runs(c: char, (w, h): (u32, u32)) -> Vec<Run> {
    let mut result = Vec::new();
    if w == 0 || h == 0 || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
        return result;
    }
    let mut metrics = Metrics::simple(w, h);
    metrics.box_thickness = ((h + 8) / 16).max(1);
    let Some(glyph) = render(u32::from(c), &metrics) else {
        return result;
    };
    if glyph.width == 0 {
        return result;
    }
    let rows = glyph.alpha.chunks_exact(glyph.width as usize);
    let mut rows = rows.enumerate().peekable();
    while let Some((y, row)) = rows.next() {
        let mut height = 1;
        while rows.next_if(|(_, next)| *next == row).is_some() {
            height += 1;
        }
        let top = i64::from(h) - i64::from(glyph.offset_y) + y as i64;
        let bottom = (top + height).clamp(0, i64::from(h));
        let top = top.clamp(0, i64::from(h));
        if bottom <= top {
            continue;
        }
        let mut x = 0;
        for span in row.chunk_by(|a, b| a == b) {
            let left = i64::from(glyph.offset_x) + x;
            x += span.len() as i64;
            let right = (i64::from(glyph.offset_x) + x).clamp(0, i64::from(w));
            let left = left.clamp(0, i64::from(w));
            if span[0] != 0 && right > left {
                result.push(Run {
                    x: left as u32,
                    y: top as u32,
                    width: (right - left) as u32,
                    height: (bottom - top) as u32,
                    alpha: span[0],
                });
            }
        }
    }
    result
}

pub(crate) fn add_symbol(
    shape: &mut Shape,
    text: &str,
    col: u16,
    size: (u32, u32),
    color: Color,
) -> bool {
    if !generated(text) {
        return false;
    }
    with_runs(text.chars().next().unwrap(), size, |runs| {
        for run in runs {
            let left = f32::from(col) * size.0 as f32 + run.x as f32;
            *shape = std::mem::take(shape).rect(
                [left, run.y as f32, run.width as f32, run.height as f32],
                color.alpha(color.a * f32::from(run.alpha) / 255.0),
            );
        }
        !runs.is_empty()
    })
}

pub(crate) fn divider_span(vertical: bool, size: (u32, u32)) -> Option<(u32, u32)> {
    with_runs(if vertical { '│' } else { '─' }, size, |runs| {
        let bounds = runs
            .iter()
            .map(|r| {
                if vertical {
                    (r.x, r.x + r.width)
                } else {
                    (r.y, r.y + r.height)
                }
            })
            .reduce(|(lo, hi), (start, end)| (lo.min(start), hi.max(end)))?;
        Some((bounds.0, bounds.1 - bounds.0))
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(c: char, w: u32, h: u32) -> Vec<u8> {
        let mut pixels = vec![0; (w * h) as usize];
        for run in runs(c, (w, h)) {
            for y in run.y..run.y + run.height {
                pixels[(y * w + run.x) as usize..(y * w + run.x + run.width) as usize]
                    .fill(run.alpha);
            }
        }
        pixels
    }
    #[test]
    fn only_the_existing_generated_symbols_use_sprites() {
        for (w, h) in [(9, 18), (9, 19), (13, 26), (18, 35)] {
            for c in SYMBOLS.chars().chain('▁'..='█') {
                assert!(
                    alpha(c, w, h).iter().any(|&a| a > 0),
                    "empty U+{:04X}",
                    c as u32
                );
            }
        }
        for text in [
            "",
            "A",
            "日",
            "/",
            "\\",
            "╱",
            "╲",
            "╳",
            "\u{e0b9}",
            "\u{e0bb}",
            "\u{e0bd}",
            "\u{e0bf}",
            "╭\u{301}",
        ] {
            assert!(!generated(text), "preserve font path for {text:?}");
        }
        assert!(runs('─', (0, 18)).is_empty());
        assert!(runs('─', (9, 0)).is_empty());
        assert!(runs('─', (u32::from(u16::MAX) + 1, 18)).is_empty());
    }

    #[test]
    fn box_drawing_edges_join_at_odd_and_even_cell_sizes() {
        for (w, h) in [(9usize, 18usize), (9, 19), (13, 26), (18, 35)] {
            for (horizontal, vertical, cross) in [('─', '│', '┼'), ('━', '┃', '╋')] {
                let horizontal = alpha(horizontal, w as u32, h as u32);
                let vertical = alpha(vertical, w as u32, h as u32);
                let cross = alpha(cross, w as u32, h as u32);
                for y in 0..h {
                    assert_eq!(horizontal[y * w], horizontal[y * w + w - 1]);
                    assert_eq!(cross[y * w], horizontal[y * w]);
                    assert_eq!(cross[y * w + w - 1], horizontal[y * w + w - 1]);
                }
                for x in 0..w {
                    assert_eq!(vertical[x], vertical[(h - 1) * w + x]);
                    assert_eq!(cross[x], vertical[x]);
                    assert_eq!(cross[(h - 1) * w + x], vertical[(h - 1) * w + x]);
                }
                assert!(horizontal.contains(&255));
            }
            let line = alpha('─', w as u32, h as u32);
            let vertical = alpha('│', w as u32, h as u32);
            for (c, right, bottom) in [
                ('╭', true, true),
                ('╮', false, true),
                ('╰', true, false),
                ('╯', false, false),
            ] {
                let corner = alpha(c, w as u32, h as u32);
                for y in 0..h {
                    if line[y * w] > 0 {
                        assert!(
                            corner[y * w + if right { w - 1 } else { 0 }] > 0,
                            "{c}: rounded horizontal endpoint must meet the line"
                        );
                    }
                }
                for x in 0..w {
                    if vertical[x] > 0 {
                        assert!(
                            corner[if bottom { (h - 1) * w + x } else { x }] > 0,
                            "{c}: rounded vertical endpoint must meet the line"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn powerline_triangles_keep_direction_and_complement_without_gaps() {
        for (w, h) in [(9usize, 18usize), (9, 19), (13, 26), (18, 35)] {
            for (upper, lower) in [('', ''), ('', '')] {
                let a = alpha(upper, w as u32, h as u32);
                let b = alpha(lower, w as u32, h as u32);
                let mut total = 0u64;
                let mut weighted_y = 0u64;
                for y in 0..h {
                    for x in 0..w {
                        let index = y * w + x;
                        assert!(
                            (i16::from(a[index]) + i16::from(b[index]) - 255).abs() <= 1,
                            "complementary triangles must cover the cell"
                        );
                        total += u64::from(a[index]);
                        weighted_y += u64::from(a[index]) * y as u64;
                    }
                }
                assert!(
                    2 * weighted_y < total * (h - 1) as u64,
                    "upper triangle direction"
                );
            }
            for (left, right) in [('', ''), ('', '')] {
                let a = alpha(left, w as u32, h as u32);
                let b = alpha(right, w as u32, h as u32);
                for y in 0..h {
                    for x in 0..w {
                        assert_eq!(a[y * w + x], b[y * w + w - 1 - x]);
                    }
                }
            }
            let mut previous = 0;
            for c in '▁'..='█' {
                let pixels = alpha(c, w as u32, h as u32);
                assert!(pixels[(h - 1) * w..].iter().all(|&a| a == 255));
                let coverage: u64 = pixels.iter().map(|&a| u64::from(a)).sum();
                assert!(coverage >= previous);
                previous = coverage;
            }
        }
    }
}
