use super::*;

#[test]
fn dedicated_image_lane_reassembles_multiple_packets_and_rejects_cross_lane_input() -> Result<()> {
    let data = "x".repeat(PACKET + 1);
    let out = Mutex::new(Vec::new());
    write_window(&out, WireCodec::Binary, Lane::Image, &data)?;
    let bytes = out.into_inner().unwrap();
    let mut reader = WindowReader::default();
    assert!(
        reader
            .read_lane::<String>(&mut bytes.as_slice(), WireCodec::Binary, Lane::Asset)
            .is_err()
    );
    let decoded: String =
        reader.read_lane(&mut bytes.as_slice(), WireCodec::Binary, Lane::Image)?;
    assert_eq!(decoded, data);
    Ok(())
}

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

#[test]
fn control_arrives_before_the_final_packet_of_a_large_view() {
    let codec = WireCodec::Binary;
    let screen = "v".repeat(PACKET + 4);
    let out = Mutex::new(Vec::new());
    write_window(&out, codec, Lane::View, &screen).unwrap();
    let bytes = out.into_inner().unwrap();
    let (first, last) = bytes.split_at(PACKET + 4);
    let out = Mutex::new(first.to_vec());
    write_window(&out, codec, Lane::Control, &1u8).unwrap();
    let mut input = out.into_inner().unwrap();
    input.extend_from_slice(last);
    let mut events = Vec::new();
    let view: String = WindowReader::default()
        .read(
            &mut input.as_slice(),
            codec,
            |_: &u8| false,
            |event| {
                events.push(event);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(events, [1]);
    assert_eq!(view, screen);
}

#[test]
fn short_writes_and_write_zero_preserve_packet_boundaries() {
    struct ShortWriter {
        body: Vec<u8>,
        capacity: usize,
    }
    impl Write for ShortWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let len = 17.min(bytes.len()).min(self.capacity - self.body.len());
            self.body.extend_from_slice(&bytes[..len]);
            Ok(len)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let value = "x".repeat(PACKET);
    let encode = |capacity| {
        let out = Mutex::new(ShortWriter {
            body: Vec::new(),
            capacity,
        });
        let result = write_window(&out, WireCodec::Binary, Lane::View, &value);
        (result, out.into_inner().unwrap().body)
    };
    let (result, bytes) = encode(usize::MAX);
    result.unwrap();
    let decoded: String = WindowReader::default()
        .read(
            &mut bytes.as_slice(),
            WireCodec::Binary,
            |_: &()| false,
            |_| panic!(),
        )
        .unwrap();
    assert_eq!(decoded, value);
    for at in [1, PACKET + 4, bytes.len() - 1] {
        let (result, partial) = encode(at);
        assert!(result.is_err());
        assert_eq!(partial, bytes[..at]);
    }
}
