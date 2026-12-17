use super::*;
use serde::{Serialize, de::DeserializeOwned};

fn assert_wire<T: Serialize + DeserializeOwned>(value: T, json: &str, binary: &[u8]) {
    // Frozen bytes, rather than a round trip through two copies of the same schema.
    assert_eq!(serde_json::to_string(&value).unwrap(), json);
    let decoded_json: T = serde_json::from_str(json).unwrap();
    let decoded_binary: T = ciborium::from_reader(binary).unwrap();
    for input in [value, decoded_json, decoded_binary] {
        let mut encoded = Vec::new();
        ciborium::into_writer(&input, &mut encoded).unwrap();
        assert_eq!(encoded.as_slice(), binary);
        assert_eq!(serde_json::to_string(&input).unwrap(), json);
    }
}

#[test]
fn pointer_motion_preserves_the_optional_held_button() {
    assert_wire(
        MouseEvent::Move(None),
        r#"{"Move":null}"#,
        b"\xa1\x64Move\xf6",
    );
    assert_wire(
        MouseEvent::Move(Some(MouseButton::Right)),
        r#"{"Move":"Right"}"#,
        b"\xa1\x64Move\x65Right",
    );
}

#[test]
fn history_selection_preserves_signed_rows_and_scroll_coordinates() {
    assert_wire(
        SelectionHit {
            col: 19,
            row: -3,
            right: true,
            scroll_offset: 512,
            screen_revision: 300,
            gesture: SelectionGesture::Shift { block: true },
        },
        concat!(
            r#"{"col":19,"row":-3,"right":true,"scroll_offset":512,"screen_revision":300,"#,
            r#""gesture":{"Shift":{"block":true}}}"#,
        ),
        b"\xa6\x63col\x13\x63row\x22\x65right\xf5\x6dscroll_offset\x19\x02\x00\
          \x6fscreen_revision\x19\x01\x2c\x67gesture\xa1\x65Shift\xa1\x65block\xf5",
    );
}

#[test]
fn drag_offer_preserves_missing_inline_payloads_and_mime_order() {
    assert_wire(
        DndEvent::DragStart {
            generation: 25,
            gesture: 7,
            operations: 3,
            mimes: vec!["text/plain".into(), "image/png".into()],
            presented: vec![None, Some(DndBytes(vec![0, 255, 97]))],
            machine: None,
        },
        concat!(
            r#"{"DragStart":{"generation":25,"gesture":7,"operations":3,"#,
            r#""mimes":["text/plain","image/png"],"presented":[null,"AP9h"],"machine":null}}"#,
        ),
        b"\xa1\x69DragStart\xa6\x6ageneration\x18\x19\x67gesture\x07\x6aoperations\x03\
          \x65mimes\x82\x6atext/plain\x69image/png\x69presented\x82\xf6\x43\x00\xff\x61\x67machine\xf6",
    );
}
