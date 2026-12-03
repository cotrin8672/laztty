//! Route the existing generated-symbol set through Sugarloaf's CPU sprites.
use crate::sugar_text::GlyphBitmap;

// Keep font-drawn ornaments, particularly U+E0B9, on the font path even though
// Sugarloaf also offers sprites for some of them.
const SYMBOLS: &str = "─━│┃┌┏┐┓└┗┘┛├┣┤┫┬┳┴┻┼╋╭╮╰╯";

pub(crate) fn rasterize(text: &str, width: u32, height: u32) -> Option<GlyphBitmap> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some()
        || !(SYMBOLS.contains(c) || ('▁'..='█').contains(&c))
        || width > u32::from(u16::MAX)
        || height > u32::from(u16::MAX)
    {
        return None;
    }
    let sprite = sugarloaf::sprite::rasterize(c as u32, width, height)?;
    Some(GlyphBitmap {
        width: u32::from(sprite.width),
        height: u32::from(sprite.height),
        left: 0,
        top: 0,
        rgba: sprite
            .bytes
            .into_iter()
            .flat_map(|a| [255, 255, 255, a])
            .collect(),
        is_color: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(c: char, w: u32, h: u32) -> Vec<u8> {
        let bitmap = rasterize(&c.to_string(), w, h).unwrap();
        assert_eq!(
            (bitmap.width, bitmap.height, bitmap.left, bitmap.top),
            (w, h, 0, 0)
        );
        assert!(!bitmap.is_color);
        assert_eq!(bitmap.rgba.len(), (w * h * 4) as usize);
        bitmap
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[3])
            .collect()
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
            assert!(
                rasterize(text, 9, 18).is_none(),
                "preserve font path for {text:?}"
            );
        }
        assert!(rasterize("─", 0, 18).is_none());
        assert!(rasterize("─", 9, 0).is_none());
        assert!(rasterize("─", u32::from(u16::MAX) + 1, 18).is_none());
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
