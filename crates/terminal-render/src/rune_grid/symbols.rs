//! Cell-aligned terminal sprites. Rune replays the cached row shape along with its text.
use qwertty_term_sprite::{Metrics, has_codepoint, render};
use rune::{Color, Shape};
use std::{cell::RefCell, collections::BTreeMap};

fn sprite_character(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let character = chars.next()?;
    let codepoint = u32::from(character);
    // These ranges encode cell graphics. Leave other private-use characters
    // and combined text to the font selected by the user. The curved
    // Powerline outlines U+E0B5 and U+E0B7 use the font's narrower curves.
    (chars.next().is_none()
        && matches!(
            codepoint,
            0x2500..=0x259f | 0x2800..=0x28ff | 0xe0b0..=0xe0b4 | 0xe0b6 | 0xe0b8..=0xe0bf
                | 0x1cc00..=0x1cebf | 0x1fb00..=0x1fbff
        )
        && has_codepoint(codepoint))
    .then_some(character)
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
    // Use an exact fraction grid before snapping the edges of blocks to the
    // cell. Left/right and top/bottom blocks then share the same dividing pixel
    // even when their fractional boundary falls between pixels.
    let (raster_w, raster_h) = match c {
        '▀'..='▟' | '\u{1fb70}'..='\u{1fb94}' => (w.next_multiple_of(8), h.next_multiple_of(8)),
        '\u{1fb00}'..='\u{1fb3b}' => (w.next_multiple_of(2), h.next_multiple_of(3)),
        '\u{1cd00}'..='\u{1cde5}' => (w.next_multiple_of(2), h.next_multiple_of(4)),
        '\u{1ce90}'..='\u{1ceaf}' => (w.next_multiple_of(4), h.next_multiple_of(4)),
        _ => (w, h),
    };
    let mut metrics = Metrics::simple(raster_w, raster_h);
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
        let top = i64::from(raster_h) - i64::from(glyph.offset_y) + y as i64;
        let bottom = snap_edge(top + height, raster_h, h);
        let top = snap_edge(top, raster_h, h);
        if bottom <= top {
            continue;
        }
        let mut x = 0;
        for span in row.chunk_by(|a, b| a == b) {
            let left = i64::from(glyph.offset_x) + x;
            x += span.len() as i64;
            let right = snap_edge(i64::from(glyph.offset_x) + x, raster_w, w);
            let left = snap_edge(left, raster_w, w);
            if span[0] != 0 && right > left {
                result.push(Run {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                    alpha: span[0],
                });
            }
        }
    }
    result
}

fn snap_edge(edge: i64, raster_size: u32, cell_size: u32) -> u32 {
    let raster_size = i64::from(raster_size);
    u32::try_from(
        (edge.clamp(0, raster_size) * i64::from(cell_size) + raster_size / 2) / raster_size,
    )
    .unwrap_or(0)
}

pub(crate) fn add_symbol(
    shape: &mut Shape,
    text: &str,
    col: u16,
    size: (u32, u32),
    color: Color,
) -> bool {
    let Some(character) = sprite_character(text) else {
        return false;
    };
    with_runs(character, size, |runs| {
        for run in runs {
            let left = f32::from(col) * size.0 as f32 + run.x as f32;
            *shape = std::mem::take(shape).rect(
                [left, run.y as f32, run.width as f32, run.height as f32],
                color.alpha(color.a * f32::from(run.alpha) / 255.0),
            );
        }
        // The all-clear Braille pattern is intentionally empty.
        !runs.is_empty() || character == '\u{2800}'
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
    fn ordinary_glyphs_and_clusters_keep_their_font() {
        for text in [
            "",
            "A",
            "日",
            "/",
            "\\",
            "\u{e0a0}",
            "\u{e0b5}",
            "\u{e0b7}",
            "\u{e0c0}",
            "\u{f07c}",
            "\u{1fbca}",
            "╭\u{301}",
            "▐\u{fe0f}",
        ] {
            assert_eq!(sprite_character(text), None, "{text:?}");
        }
        assert!(runs('─', (0, 18)).is_empty());
        assert!(runs('─', (9, 0)).is_empty());
        assert!(runs('─', (u32::from(u16::MAX) + 1, 18)).is_empty());
    }

    #[test]
    fn block_art_and_terminal_lines_are_routed_to_sprites() {
        let characters = "▎▐▛▜▌▝▘█═║╬╱⡇⣿🬀🮎\u{1cc21}\u{e0b9}\u{2800}";
        for size in [(9, 18), (12, 24)] {
            for text in characters.chars() {
                assert!(
                    add_symbol(
                        &mut Shape::new(),
                        text.encode_utf8(&mut [0; 4]),
                        0,
                        size,
                        Color::p3(1., 1., 1.),
                    ),
                    "U+{:04X} fell back to the text font at {size:?}",
                    u32::from(text),
                );
            }
        }
    }

    #[test]
    fn fractional_blocks_share_the_same_pixel_boundaries() {
        for (w, h) in [(9, 18), (9, 19), (10, 18), (13, 27)] {
            for pair in [
                ('▌', '▐'),
                ('▀', '▄'),
                ('▛', '▗'),
                ('▜', '▖'),
                ('▊', '\u{1fb87}'),
                ('\u{1fb82}', '▆'),
                ('\u{1cd0d}', '\u{1cdd5}'),
            ] {
                for (a, b) in alpha(pair.0, w, h).into_iter().zip(alpha(pair.1, w, h)) {
                    assert_eq!(u16::from(a) + u16::from(b), 255, "{pair:?} at {w}×{h}");
                }
            }
        }
        assert_eq!(
            &alpha('▐', 9, 18)[..9],
            &[0, 0, 0, 0, 0, 255, 255, 255, 255]
        );
        assert!(alpha('▂', 9, 18)[..14 * 9].iter().all(|&a| a == 0));
        assert!(alpha('▂', 9, 18)[14 * 9..].iter().all(|&a| a == 255));
    }

    #[test]
    fn sixteen_mosaic_tiles_divide_an_odd_cell_without_overlap() {
        let mut coverage = [0u16; 9 * 19];
        for c in '\u{1ce90}'..='\u{1ce9f}' {
            for (total, pixel) in coverage.iter_mut().zip(alpha(c, 9, 19)) {
                *total += u16::from(pixel);
            }
        }
        assert!(coverage.iter().all(|&pixel| pixel == 255));
    }

    #[test]
    fn box_drawing_edges_join_at_odd_and_even_cell_sizes() {
        for (w, h) in [(9usize, 18usize), (9, 19), (13, 26), (18, 35)] {
            for (horizontal, vertical, cross) in [('─', '│', '┼'), ('━', '┃', '╋'), ('═', '║', '╬')]
            {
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
