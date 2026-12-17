use super::*;

#[test]
fn rejects_invalid_lane_size_sequence_and_push_kind() {
    for header in [
        0u32,
        3 << 30 | 1,
        1 << 16 | 1,
        0xffff,
        1 << 30 | 1,
        2 << 30 | 1,
    ] {
        let mut input = header.to_le_bytes().to_vec();
        input.push(if header >> 30 == 1 { 1 } else { 0 });
        let err = WindowReader::default()
            .read::<u8, u8>(
                &mut input.as_slice(),
                WireCodec::Binary,
                |push| *push == 1,
                |_| panic!(),
            )
            .unwrap_err();
        assert!(err.to_string().contains("window"));
    }
}

#[test]
fn incomplete_asset_survives_control_and_two_completed_views() {
    for codec in [WireCodec::Json, WireCodec::Binary] {
        let packet = |lane, value: &str| {
            let out = Mutex::new(Vec::new());
            write_window(&out, codec, lane, &value).unwrap();
            out.into_inner().unwrap()
        };
        let text = "asset".repeat(PACKET / 5 + 1);
        let asset = packet(Lane::Asset, &text);
        let (first, last) = asset.split_at(PACKET + 4);
        let mut bytes = first.to_vec();
        bytes.extend(packet(Lane::Control, "event"));
        bytes.extend(packet(Lane::View, "first"));
        bytes.extend(packet(Lane::View, "second"));
        bytes.extend(last);
        bytes.extend(packet(Lane::View, "third"));
        let mut input = bytes.as_slice();
        let mut reader = WindowReader::default();
        let mut events = Vec::new();
        for expected in ["first", "second", "third"] {
            let view: String = reader
                .read(
                    &mut input,
                    codec,
                    |value: &String| value.starts_with("asset"),
                    |push| {
                        events.push(push);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(view, expected);
            assert_eq!(events.len(), if view == "third" { 2 } else { 1 });
        }
        assert_eq!(events, ["event", text.as_str()]);
        assert!(input.is_empty());
    }
}
