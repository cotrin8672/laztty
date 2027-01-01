use laztty_wire::{
    WireCodec,
    frame::{
        ReceivedCells, WireFrame, WireImageMetaCache, WireImagePixelCache, read_test_view,
        test_delta::{Snapshot, base, grid, view, wire_frame},
        test_frame, write_test_view,
    },
};
use std::io::{self, Read};

struct Fragmented<'a>(&'a [u8], usize);
impl Read for Fragmented<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.1);
        self.0.read(&mut buf[..n])
    }
}

fn transmit(snapshot: Snapshot, op: u8) -> Snapshot {
    let codec = if op & 2 == 0 {
        WireCodec::Json
    } else {
        WireCodec::Binary
    };
    let mut data = Vec::new();
    write_test_view(&mut data, &snapshot, codec).unwrap();
    let chunk = 1 + usize::from(op >> 3);
    if op & 128 != 0 {
        let cut = data.len() - 1 - usize::from(op) % data.len();
        assert!(read_test_view::<Snapshot>(&mut Fragmented(&data[..cut], chunk), codec).is_err());
    }
    read_test_view(&mut Fragmented(&data, chunk), codec).unwrap()
}

fn check_images(input: &[u8]) {
    let mut sender = WireImageMetaCache::default();
    let mut receiver = WireImagePixelCache::default();
    let mut frame = test_frame();
    frame.images.truncate(1);
    for &op in input {
        if op % 8 == 0 {
            sender = Default::default();
            receiver = Default::default();
        }
        let image = &mut frame.images[0].image;
        image.id = u32::from(op % 4);
        image.generation = u64::from(op >> 2);
        image.rgba = std::sync::Arc::from([op; 8]);
        let mut sent = Vec::new();
        let wire = WireFrame::encode_with_cache(&frame, &mut 1024, None, Some(&sender), &mut sent)
            .unwrap();
        // Raw image payloads are only valid on the binary lane.
        let mut wire = transmit(view(1, vec![wire]), op | 2).panes.remove(0).frame;
        wire.touch_cached_images(&mut receiver).unwrap();
        wire.commit_uncached_images(&mut receiver).unwrap();
        sender.touch_or_confirm(&sent);
        let got = wire.into_frame().unwrap();
        assert_eq!(got.images[0].image.rgba, frame.images[0].image.rgba);
    }
}

/// Each byte chooses the transport, read size and edit. With bit 7 set,
/// also interrupt a packet. Low decimal digits 3..=6 corrupt one field
/// of an otherwise valid patch, then require resynchronization.
pub fn check_session_wire(input: &[u8]) {
    let Some(&first) = input.first() else {
        return;
    };
    if input.len() > 32 {
        return;
    }
    if first % 4 == 2 {
        check_images(input);
        return;
    }
    let cols = 4 + u16::from(first % 9);
    let mut frame = grid(cols, 8 + u16::from(first % 8));
    let mut rx = ReceivedCells::default();
    let mut initial = transmit(view(1, vec![wire_frame(&frame, None)]), first);
    assert!(rx.apply(&mut initial).unwrap());
    for (index, &op) in input.iter().enumerate() {
        let rev = index as u64 + 1;
        let prior = base(&frame);
        let cells = frame.cells_mut();
        let at = usize::from(op) % cells.len();
        match op % 10 {
            0 => cells.rotate_left(usize::from(cols)),
            1 => cells.rotate_right(usize::from(cols)),
            _ => cells[at].text = if op & 4 == 0 { "x" } else { "e\u{301}" }.into(),
        }
        let invalid = matches!(op % 10, 3..=6);
        let mut wire = wire_frame(&frame, Some((&prior, rev)));
        assert_eq!(wire.cell_delta_base_for_test(), Some(rev));
        if invalid {
            let mut value = serde_json::to_value(wire).unwrap();
            let delta = &mut value["cell_delta"];
            match op % 10 {
                3 => delta["base"] = 0.into(),
                4 => delta["shift"] = 2.into(),
                5 => delta["rows"] = serde_json::json!([op, op]),
                _ => delta["text_bytes"] = u32::MAX.into(),
            }
            wire = serde_json::from_value(value).unwrap();
        }
        let mut next = transmit(view(rev + 1, vec![wire]), op);
        assert_eq!(rx.apply(&mut next).unwrap(), !invalid);
        if invalid {
            next = transmit(view(rev + 1, vec![wire_frame(&frame, None)]), op);
            assert!(rx.apply(&mut next).unwrap());
        }
        let got = next.panes.remove(0).frame.into_frame().unwrap();
        assert_eq!(got.cells, frame.cells);
    }
}
