use super::super::{Lane, read_view_with, write_view_with, write_window};
use super::{WireCodec, read_with, write_with};
use std::sync::Mutex;

// These fixtures describe the protocol bytes, not a second call to the
// serializer. A matching bug on both sides must still fail this test.
#[test]
fn ordinary_messages_and_short_views_have_identical_bytes() {
    for (codec, body) in [
        (WireCodec::Json, b"\"hi\\n\"".as_slice()),
        (WireCodec::Binary, b"\x63hi\n".as_slice()),
    ] {
        let mut expected = (body.len() as u32).to_le_bytes().to_vec();
        expected.extend_from_slice(body);
        let mut regular = Vec::new();
        write_with(&mut regular, &"hi\n", codec).unwrap();
        assert_eq!(regular, expected);
        let mut view = Vec::new();
        write_view_with(&mut view, &"hi\n", codec).unwrap();
        assert_eq!(view, expected);
        assert_eq!(
            read_with::<String>(&mut &regular[..], codec).unwrap(),
            "hi\n"
        );
        assert_eq!(
            read_view_with::<String>(&mut &view[..], codec).unwrap(),
            "hi\n"
        );
    }
}

#[test]
fn window_packets_include_header_in_the_64_kib_limit() {
    const PAYLOAD: usize = 65_536 - 4;
    for (lane, bits) in [
        (Lane::View, 0u32),
        (Lane::Control, 1 << 30),
        (Lane::Asset, 2 << 30),
    ] {
        for size in [PAYLOAD - 1, PAYLOAD, PAYLOAD + 1] {
            for codec in [WireCodec::Json, WireCodec::Binary] {
                let (text, body) = match codec {
                    WireCodec::Json => {
                        let text = "x".repeat(size - 2);
                        let body = format!("\"{text}\"").into_bytes();
                        (text, body)
                    }
                    WireCodec::Binary => {
                        let text = "x".repeat(size - 3);
                        let mut body = vec![0x79];
                        body.extend_from_slice(&(text.len() as u16).to_be_bytes());
                        body.extend_from_slice(text.as_bytes());
                        (text, body)
                    }
                };
                let mut expected = Vec::new();
                if size > PAYLOAD {
                    expected.extend_from_slice(&(bits | 0x2000_fffc).to_le_bytes());
                    expected.extend_from_slice(&body[..PAYLOAD]);
                    expected.extend_from_slice(&(bits | 0x0001_0001).to_le_bytes());
                    expected.push(body[PAYLOAD]);
                } else {
                    expected.extend_from_slice(&(bits | size as u32).to_le_bytes());
                    expected.extend_from_slice(&body);
                }
                let writer = Mutex::new(Vec::new());
                write_window(&writer, codec, lane, &text).unwrap();
                assert!(
                    writer.into_inner().unwrap() == expected,
                    "{codec:?} {bits} {size}"
                );
            }
        }
    }
}
