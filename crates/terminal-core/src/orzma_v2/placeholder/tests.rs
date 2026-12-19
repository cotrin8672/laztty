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
