use super::*;

struct TestWriter {
    bytes: Vec<u8>,
    max_write: usize,
    stop_at: usize,
    stop_kind: io::ErrorKind,
    flush_fails: bool,
    attempts: usize,
    failures: usize,
    flushes: usize,
}

impl TestWriter {
    fn new(max_write: usize) -> Self {
        Self {
            bytes: Vec::new(),
            max_write,
            stop_at: usize::MAX,
            stop_kind: io::ErrorKind::BrokenPipe,
            flush_fails: false,
            attempts: 0,
            failures: 0,
            flushes: 0,
        }
    }
}

impl Write for TestWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        assert!(!data.is_empty() && data.len() <= CHUNK_BYTES);
        if self.bytes.len() == self.stop_at {
            self.failures += 1;
            return if self.stop_kind == io::ErrorKind::WriteZero {
                Ok(0)
            } else {
                Err(io::Error::new(self.stop_kind, "peer closed the test pipe"))
            };
        }
        self.attempts += 1;
        if self.attempts % 7 == 1 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = data
            .len()
            .min(self.max_write)
            .min(self.stop_at - self.bytes.len());
        self.bytes.extend_from_slice(&data[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.flush_fails {
            return Err(io::Error::other("test flush failed"));
        }
        Ok(())
    }
}

fn wire_bytes(body: &[u8], chunks: &[usize]) -> Vec<u8> {
    let mut wire = Vec::new();
    if chunks.is_empty() {
        wire.extend_from_slice(&(body.len() as u32).to_le_bytes());
        wire.extend_from_slice(body);
    } else {
        wire.extend_from_slice(&0u32.to_le_bytes());
        let mut offset = 0;
        for &size in chunks {
            wire.extend_from_slice(&(size as u32).to_le_bytes());
            wire.extend_from_slice(&body[offset..offset + size]);
            offset += size;
        }
        assert_eq!(offset, body.len());
        wire.extend_from_slice(&0u32.to_le_bytes());
    }
    wire
}

#[test]
fn preserves_framing_at_chunk_boundaries_with_short_writes() {
    // Lengths include the JSON quotes. The 64 KiB string itself bypasses the
    // serializer's BufWriter, so its quotes are separate logical chunks.
    for (length, chunks) in [
        (CHUNK_BYTES - 1, &[][..]),
        (CHUNK_BYTES, &[][..]),
        (CHUNK_BYTES + 1, &[CHUNK_BYTES, 1][..]),
        (CHUNK_BYTES + 2, &[1, CHUNK_BYTES, 1][..]),
        (
            2 * CHUNK_BYTES + 3,
            &[1, CHUNK_BYTES, CHUNK_BYTES, 1, 1][..],
        ),
    ] {
        let value = "x".repeat(length - 2);
        let json = format!("\"{value}\"");
        let expected = wire_bytes(json.as_bytes(), chunks);
        for max_write in [1, 17, CHUNK_BYTES - 3, CHUNK_BYTES] {
            let mut writer = TestWriter::new(max_write);
            write_view(&mut writer, &value).unwrap();
            assert_eq!(writer.bytes, expected, "length {length}, write {max_write}");
            assert_eq!(writer.flushes, 1);
            let mut bytes = writer.bytes.as_slice();
            assert!(read_view::<String>(&mut bytes).unwrap() == value);
            assert!(bytes.is_empty());
        }
    }
}

#[test]
fn reports_failed_writes_and_flush_without_retrying_the_view() {
    let value = "x".repeat(2 * CHUNK_BYTES);
    let json = format!("\"{value}\"");
    let expected = wire_bytes(json.as_bytes(), &[1, CHUNK_BYTES, CHUNK_BYTES, 1]);
    for stop_at in [2, CHUNK_BYTES + 3, expected.len() - 2] {
        let mut writer = TestWriter::new(251);
        writer.stop_at = stop_at;
        let error = write_view(&mut writer, &value).unwrap_err();
        assert_eq!(error.to_string(), "peer closed the test pipe");
        assert!(writer.bytes == expected[..stop_at]);
        assert_eq!(writer.failures, 1);
        assert_eq!(writer.flushes, 0);
    }

    let mut writer = TestWriter::new(251);
    writer.stop_at = CHUNK_BYTES;
    writer.stop_kind = io::ErrorKind::WriteZero;
    let error = write_view(&mut writer, &value).unwrap_err();
    assert_eq!(error.to_string(), "failed to write whole buffer");
    assert!(writer.bytes == expected[..CHUNK_BYTES]);
    assert_eq!(writer.failures, 1);
    assert_eq!(writer.flushes, 0);

    let mut writer = TestWriter::new(251);
    writer.flush_fails = true;
    let error = write_view(&mut writer, &value).unwrap_err();
    assert_eq!(error.to_string(), "test flush failed");
    assert!(writer.bytes == expected);
    assert_eq!(writer.flushes, 1);
}

#[test]
fn framing_does_not_count_toward_the_view_budget() {
    let mut transport = TestWriter::new(CHUNK_BYTES);
    let mut writer = ChunkWriter {
        writer: &mut transport,
        budget: 5,
        packet: None,
    };
    writer.write_all(b"abc").unwrap();
    writer.write_all(b"de").unwrap();
    let error = writer.write(b"f").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "session view exceeds size limit");
    writer.finish().unwrap();
    assert_eq!(transport.bytes, wire_bytes(b"abcde", &[3, 2]));
}

#[test]
fn cbor_text_headers_and_view_chunk_boundaries_are_stable() {
    for (len, header, chunks) in [
        (65_532, &[0x79, 0xff, 0xfc][..], &[][..]),
        (65_533, &[0x79, 0xff, 0xfd][..], &[][..]),
        (65_534, &[0x79, 0xff, 0xfe][..], &[3, 65_534][..]),
        (65_536, &[0x7a, 0, 1, 0, 0][..], &[5, 65_536][..]),
    ] {
        let value = "x".repeat(len);
        let body = [header, value.as_bytes()].concat();
        let mut writer = TestWriter::new(17);
        write_view_with(&mut writer, &value, WireCodec::Binary).unwrap();
        assert!(writer.bytes == wire_bytes(&body, chunks), "length {len}");
        assert_eq!(writer.flushes, 1);
        let mut input = writer.bytes.as_slice();
        assert!(read_view_with::<String>(&mut input, WireCodec::Binary).unwrap() == value);
        assert!(input.is_empty());
    }
}

#[test]
fn cbor_chunked_view_requires_terminator_and_no_trailing_value() {
    for bytes in [wire_bytes(&[7, 8], &[1, 1]), wire_bytes(&[7, 8], &[2])] {
        assert!(read_view_with::<u8>(&mut bytes.as_slice(), WireCodec::Binary).is_err());
    }
    let mut bytes = wire_bytes(&[7], &[1]);
    bytes.pop();
    assert!(read_view_with::<u8>(&mut bytes.as_slice(), WireCodec::Binary).is_err());
}

#[test]
fn legacy_view_drops_only_over_budget_pixels_not_text() {
    use crate::frame::{WireFrame, test_frame};
    let frame = test_frame();
    let pane = |id| PaneFrame {
        id,
        rect: [0, 0, frame.cols, frame.rows],
        frame: WireFrame::from_frame(&frame, &mut 100).unwrap(),
        history_rows: 0,
        screen_revision: None,
    };
    let mut panes = [pane(1), pane(2)];
    let first = panes[0].frame.image_byte_count();
    assert!(first > 0);
    assert!(omit_excess_images(&mut panes, first));
    let mut bytes = Vec::new();
    write_legacy_view(&mut bytes, panes, |panes| panes).unwrap();
    let [first, second]: [PaneFrame; 2] = crate::read(&mut bytes.as_slice()).unwrap();
    let first = first.frame.into_frame().unwrap();
    let second = second.frame.into_frame().unwrap();
    assert_eq!(first.images.len(), frame.images.len());
    for (restored, expected) in first.images.iter().zip(frame.images) {
        assert_eq!(restored.image.rgba, expected.image.rgba);
    }
    assert!(second.images.is_empty());
    assert_eq!(second.cells, frame.cells);
}
