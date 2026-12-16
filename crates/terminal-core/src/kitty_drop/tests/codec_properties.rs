use super::*;
use proptest::prelude::*;

#[test]
fn metadata_and_encoded_payload_have_separate_byte_limits() {
    // 256 is laztty's metadata cap; kitty caps the payload *after* base64 encoding.
    for fields_len in 255..=257 {
        let prefix = "t=q:i=7:Z=";
        let fields = format!("{prefix}{}", "a".repeat(fields_len - prefix.len()));
        for payload_len in 4095..=4097 {
            let payload = vec![b'A'; payload_len];
            let parsed = DropRequest::parse(fields.as_bytes(), &payload);
            assert_eq!(
                parsed.is_some(),
                fields_len <= 256 && payload_len <= 4096,
                "fields={fields_len}, payload={payload_len}"
            );
            if let Some(record) = parsed {
                assert_eq!((record.meta.kind, record.meta.id), (Some(b'q'), 7));
                assert_eq!(record.payload, payload);
            }
        }
    }
}

#[test]
fn ignore_unknown_keys_but_reject_bad_known_fields_and_invalid_data() {
    let limits = b"t=m:Z=future:x=-2147483648:Y=4294967295:i=4294967295";
    let meta = DropRequest::parse(limits, b"").unwrap().meta;
    assert_eq!(meta.x, i64::from(i32::MIN));
    assert_eq!(meta.big_y, i64::from(u32::MAX));
    assert_eq!(meta.id, u32::MAX);
    for bad in [
        "t=mm",
        "m=2",
        "i=-1",
        "i=4294967296",
        "x=-2147483649",
        "Y=4294967296",
        "X=future",
    ] {
        assert!(DropRequest::parse(bad.as_bytes(), b"").is_none(), "{bad}");
    }

    // The record layer does not interpret payloads (which can also be text).
    let record = DropRequest::parse(b"t=p:x=0", b"????").unwrap();
    assert!(
        codec::Base64Stream::default()
            .push(&record.payload, true)
            .is_none()
    );
}

fn check_records(id: u32, index: u8, data: &[u8], end: bool) {
    let header = format!("t=r:x={index}:y=0:Y=0:X=0");
    let mut wire = String::new();
    codec::data_records(&mut wire, id, &header, data, end);

    // Check framing independently of the parser, then check each decoded chunk.
    let suffix = if id == 0 {
        String::new()
    } else {
        format!(":i={id}")
    };
    let mut records = wire.as_str();
    for chunk in data.chunks(3072) {
        let (record, rest) = records.split_once("\x1b\\").unwrap();
        records = rest;
        let (fields, payload) = record
            .strip_prefix("\x1b]72;")
            .unwrap()
            .split_once(';')
            .unwrap();
        assert_eq!(fields, format!("{header}:m=1{suffix}"));
        assert!(payload.len() <= 4096);
        let record = DropRequest::parse(fields.as_bytes(), payload.as_bytes()).unwrap();
        assert_eq!(record.meta.kind, Some(b'r'));
        assert!(record.meta.more && record.meta.has_x && record.meta.has_y);
        assert_eq!((record.meta.id, record.meta.x), (id, i64::from(index)));
        assert_eq!(STANDARD.decode(record.payload).unwrap(), chunk);
    }
    if end {
        assert_eq!(records, format!("\x1b]72;{header}:m=0{suffix};\x1b\\"));
    } else {
        assert!(records.is_empty());
    }
}

#[test]
fn empty_partial_and_full_records_have_exactly_the_requested_terminator() {
    for size in [0, 1, 2, 3071, 3072, 3073, 6144, 6145] {
        for end in [false, true] {
            check_records(0, 1, &vec![0xfb; size], end);
        }
    }
}

proptest! {
    #![proptest_config(cases(64))]

    #[test]
    fn every_emitted_drop_record_preserves_its_key_and_bytes(
        id in any::<u32>(),
        index in 1..=64u8,
        data in prop::collection::vec(any::<u8>(), 0..=6145),
        end in any::<bool>()
    ) {
        check_records(id, index, &data, end);
    }
}
