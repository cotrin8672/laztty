use std::sync::Once;

use rune::{Family, TextStyle};

const FAMILY: &str = "Laztty Emoji Flags";
const FONT: &[u8] = include_bytes!("../../assets/laztty-emoji-flags.ttf");
pub(super) const NIGHT_BLUE_FAMILY: &str = "Laztty Night Blue";
pub(super) const NIGHT_BLUE_ADVANCE: f32 = 800. / 1024.;
const NIGHT_BLUE_FONT: &[u8] = include_bytes!("../../assets/laztty-night-blue.ttf");
const NIGHT_BLUE: [&str; 2] = ["\u{10f000}", "\u{10f001}"];

pub(super) fn register() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        rune::text::add_font(FONT);
        rune::text::add_font(NIGHT_BLUE_FONT);
    });
}

pub(crate) fn is_night_blue(text: &str) -> bool {
    NIGHT_BLUE.contains(&text)
}

pub(super) fn flag_style(text: &str, style: TextStyle) -> TextStyle {
    let mut chars = text.chars();
    let regional_pair = matches!(
        (chars.next(), chars.next(), chars.next()),
        (
            Some('\u{1f1e6}'..='\u{1f1ff}'),
            Some('\u{1f1e6}'..='\u{1f1ff}'),
            None
        )
    );
    let tag_flag = text
        .strip_prefix('\u{1f3f4}')
        .and_then(|tags| tags.strip_suffix('\u{e007f}'))
        .is_some_and(|tags| {
            !tags.is_empty()
                && tags
                    .chars()
                    .all(|c| matches!(c, '\u{e0030}'..='\u{e0039}' | '\u{e0061}'..='\u{e007a}'))
        });
    if regional_pair || tag_flag {
        style.family(Family::Named(FAMILY))
    } else {
        style
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::text::{RichLayoutOptions, TextLayout, TextSystem, resolved_family_of};

    #[test]
    fn night_blue_shapes_both_variants_as_one_color_glyph() {
        use crate::rune_font::{RuneFont, private_icon};

        let font = RuneFont::new(96, Some("Consolas"), 24., false).unwrap();
        let mut text = TextSystem::new(&[], ("Consolas", "Consolas"));
        for logo in NIGHT_BLUE {
            assert!(!private_icon(logo), "{logo:?}");
            let layout = text.layout_rich_with(
                logo,
                &[],
                font.cell_style(logo, true, true, 2),
                1.,
                None,
                RichLayoutOptions::default().byte_order(true),
            );
            let mut quads = Vec::new();
            text.glyphs_for_layout(&layout, 1., [0.; 2], false, &mut quads);
            assert_eq!(
                resolved_family_of(&TextLayout::Single(layout)).as_deref(),
                Some(NIGHT_BLUE_FAMILY),
                "{logo:?}"
            );
            assert_eq!(quads.len(), 1, "{logo:?}");
            assert!(text.color_glyph_opt(quads[0].color).is_some(), "{logo:?}");
        }
    }

    #[test]
    fn bundled_font_shapes_region_and_subdivision_flags_in_color() {
        register();
        let families = ("Consolas", "Consolas");
        let mut text = TextSystem::new(&[], families);
        let style = TextStyle::new(15., 400.).mono();
        for flag in [
            "🇯🇵",
            "🇺🇸",
            "🇪🇺",
            "🇺🇳",
            "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
            "🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
            "🏴\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
        ] {
            let layout = text.layout_rich_with(
                flag,
                &[],
                flag_style(flag, style),
                1.,
                None,
                RichLayoutOptions::default().byte_order(true),
            );
            let mut quads = Vec::new();
            text.glyphs_for_layout(&layout, 1., [0.; 2], false, &mut quads);
            assert_eq!(
                resolved_family_of(&TextLayout::Single(layout)).as_deref(),
                Some(FAMILY),
                "{flag:?}"
            );
            assert_eq!(quads.len(), 1, "{flag:?}");
            assert!(text.color_glyph_opt(quads[0].color).is_some(), "{flag:?}");
        }

        for text in ["A", "🇯", "🏴", "🏳️‍🌈", "☺︎", "☺️", "👨‍👩‍👧‍👦", "1️⃣"]
        {
            assert_eq!(flag_style(text, style), style, "{text:?}");
        }
    }
}
