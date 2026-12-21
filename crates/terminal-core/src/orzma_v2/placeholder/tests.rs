use super::*;
const C: Colors = Colors {
    foreground: 0x123456,
    underline: 2,
};

#[test]
fn expands_all_left_ward_forms_without_using_palette_appearance() {
    let first = Marker::decode("\u{10eeef}\u{030d}\u{0305}\u{030e}", C, None).unwrap();
    assert_eq!(first.content.get(), 0x02123456);
    assert_eq!(
        (first.row, first.col, first.placement.unwrap().get()),
        (1, 0, 2)
    );
    let second = Marker::decode("\u{10eeef}", C, Some(first)).unwrap();
    let third = Marker::decode("\u{10eeef}\u{030d}", C, Some(second)).unwrap();
    let fourth = Marker::decode("\u{10eeef}\u{030d}\u{0310}", C, Some(third)).unwrap();
    assert_eq!([second.col, third.col, fourth.col], [1, 2, 3]);
    assert_eq!(fourth.content, first.content);
    let new = Marker::decode("\u{10eeef}\u{030e}", C, Some(fourth)).unwrap();
    assert_eq!((new.row, new.col, new.content.get()), (2, 0, 0x123456));
}

#[test]
fn denies_kitty_marker_invalid_high_byte_and_out_of_table_marks() {
    let high = char::from_u32(diacritics::CODEPOINTS[256]).unwrap();
    let large = format!("{BASE}\u{0305}\u{0305}{high}");
    assert_eq!(Marker::decode(&large, C, None), None);
    assert_eq!(Marker::decode("\u{10eeee}\u{0305}", C, None), None);
    assert_eq!(Marker::decode("\u{10eeef}\u{0300}", C, None), None);
    let no_data = Colors {
        foreground: 0,
        underline: 0,
    };
    assert_eq!(Marker::decode("\u{10eeef}", no_data, None), None);
}

#[test]
fn partial_edge_is_allowed_but_inner_holes_and_duplicate_origins_are_not() {
    let mut shape = Shape::default();
    let start = Marker::decode("\u{10eeef}\u{030d}\u{0305}", C, None).unwrap();
    let next = Marker::decode("\u{10eeef}", C, Some(start)).unwrap();
    shape.add((3, 0), start);
    assert_eq!(shape.rectangle(10, 5, false, (2, 2)), None);
    shape.add((4, 0), next);
    assert_eq!(shape.rectangle(10, 5, false, (2, 2)), Some((3, -1)));
    assert_eq!(shape.rectangle(10, 5, true, (2, 2)), None);
    shape.add((7, 1), start);
    assert_eq!(shape.rectangle(10, 5, false, (2, 2)), None);
}

#[test]
fn kitty_coordinate_indices_match_reference_points() {
    // https://github.com/kovidgoyal/kitty/blob/master/gen/rowcolumn-diacritics.txt
    let examples = [
        (0, 0x0305),
        (1, 0x030d),
        (31, 0x0484),
        (63, 0x0658),
        (127, 0x082c),
        (191, 0x1de1),
        (254, 0xa8e4),
        (255, 0xa8e5),
        (256, 0xa8e6),
        (296, 0x1d244),
    ];
    assert_eq!(diacritics::CODEPOINTS.len(), 297);
    for (i, point) in examples {
        assert_eq!(diacritics::CODEPOINTS[i], point);
        assert_eq!(
            index(char::from_u32(point).unwrap()),
            Ok(u16::try_from(i).unwrap())
        );
    }
}

#[test]
fn marker_rejects_either_unrepresentable_color_and_extra_marks() {
    let invalid = 1 << 24;
    for colors in [
        Colors {
            foreground: invalid,
            ..C
        },
        Colors {
            underline: invalid,
            ..C
        },
    ] {
        assert_eq!(Marker::decode("\u{10eeef}\u{0305}", colors, None), None);
    }
    assert_eq!(
        Marker::decode("\u{10eeef}\u{0305}\u{0305}\u{0305}\u{0305}", C, None),
        None,
    );
    let limit = Colors {
        foreground: 0xff_ffff,
        underline: 0xff_ffff,
    };
    let marker = Marker::decode("\u{10eeef}\u{0305}", limit, None).unwrap();
    assert_eq!(marker.content.get(), 0xff_ffff);
    assert_eq!(marker.placement.unwrap().get(), 0xff_ffff);
}

#[test]
fn left_inheritance_does_not_cross_the_last_kitty_column() {
    let last = Marker::decode("\u{10eeef}\u{0305}\u{1d244}", C, None).unwrap();
    assert_eq!((last.row, last.col), (0, 296));
    assert_eq!(Marker::decode("\u{10eeef}", C, Some(last)), None);
}
