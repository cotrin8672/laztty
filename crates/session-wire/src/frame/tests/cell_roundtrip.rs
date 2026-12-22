use super::{WireFrame, encode, frame};
use crate::{
    WireCodec,
    frame::{read_test_view, write_test_view},
};
use laztty_display::{Cell, PrecedingRow, Rgb, Underline, UnderlineStyle};
use proptest::prelude::*;

fn rgb() -> impl Strategy<Value = Rgb> {
    (any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(r, g, b)| Rgb { r, g, b })
}

fn ink() -> impl Strategy<Value = Cell> {
    let underline = prop::option::of((
        prop::sample::select(vec![
            UnderlineStyle::Single,
            UnderlineStyle::Double,
            UnderlineStyle::Curly,
            UnderlineStyle::Dotted,
            UnderlineStyle::Dashed,
        ]),
        prop::option::of(rgb()),
    ));
    (rgb(), rgb(), any::<[bool; 4]>(), underline).prop_map(
        |(fg, bg, [default_background, bold, italic, strikeout], underline)| Cell {
            text: Default::default(),
            fg,
            bg,
            default_background,
            bold,
            italic,
            underline: underline.map(|(style, color)| Underline { style, color }),
            strikeout,
            wide: false,
            wide_spacer: false,
        },
    )
}

fn pairs() -> impl Strategy<Value = [Cell; 2]> {
    let text = prop::sample::select(vec!["", "a", "e\u{301}", "Ω\u{304}"]);
    let wide = prop::sample::select(vec!["日", "👩\u{200d}💻", "🇯🇵"]);
    (ink(), ink(), text, wide, any::<bool>()).prop_map(
        |(mut first, mut second, text, wide_text, wide)| {
            first.text = if wide { wide_text } else { text }.into();
            first.wide = wide;
            second.wide_spacer = wide;
            [first, second]
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn styled_cells_and_wide_pairs_roundtrip_in_visible_and_overscan_rows(
        pairs in prop::collection::vec(pairs(), 6),
    ) {
        let mut source = frame();
        source.cols = 4;
        source.rows = 2;
        source.selection.clear();
        source.input_position = None;
        source.cursor = None;
        source.images.clear();
        source.webviews.clear();
        source.next_image_frame = None;
        source.cells = pairs[..4].iter().flatten().cloned().collect::<Vec<_>>().into();
        let preceding = pairs[4..].iter().flatten().cloned().collect::<Vec<_>>();
        source.preceding = Some(PrecedingRow {
            cursor: None,
            cells: preceding.clone(),
            selection: Default::default(),
        });
        let wire = encode(&source);

        for codec in [WireCodec::Json, WireCodec::Binary] {
            let mut bytes = Vec::new();
            write_test_view(&mut bytes, &wire, codec).unwrap();
            let restored = read_test_view::<WireFrame>(&mut bytes.as_slice(), codec)
                .unwrap()
                .into_frame()
                .unwrap();
            prop_assert_eq!(&restored.cells, &source.cells);
            let restored_row = restored.preceding.expect("overscan row was dropped");
            prop_assert_eq!(restored_row.cells.as_slice(), preceding.as_slice());
        }
    }
}
