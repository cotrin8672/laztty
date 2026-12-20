//! Exercise the shared frame codec with the real Windows application envelopes.
use super::WireFrame;
pub(crate) use super::test_frame as frame;
use std::sync::Arc;

#[test]
fn transfers_a_presented_image_over_64_mib_on_the_view_wire() {
    let mut frame = frame();
    let width = 4096;
    let height = 4097;
    let size = (width * height * 4) as usize;
    let mut rgba = vec![17; size];
    rgba[size - 4..].copy_from_slice(&[3, 7, 21, 255]);
    let rgba: Arc<[u8]> = Arc::from(rgba);
    for placement in &mut frame.images {
        placement.image.width = width;
        placement.image.height = height;
        placement.image.rgba = rgba.clone();
    }
    let mut remaining = laztty_terminal_api::MAX_FRAME_IMAGE_BYTES;
    let encoded = WireFrame::from_frame(&frame, &mut remaining).unwrap();
    assert_eq!(encoded.image_byte_count(), size);
    let mut bytes = Vec::new();
    crate::session_wire::write_view(&mut bytes, &encoded).unwrap();
    crate::session_wire::write(&mut bytes, &crate::session_wire::Request::List).unwrap();
    assert!(crate::session_wire::read::<WireFrame>(&mut bytes.as_slice()).is_err());
    let mut wire = bytes.as_slice();
    let decoded: WireFrame = crate::session_wire::read_view(&mut wire).unwrap();
    assert!(matches!(
        crate::session_wire::read(&mut wire).unwrap(),
        crate::session_wire::Request::List
    ));
    assert!(wire.is_empty());
    let decoded = decoded.into_frame().unwrap();
    assert_eq!(decoded.images.len(), 2);
    assert_eq!(&decoded.images[0].image.rgba[..], &rgba[..]);
    assert!(Arc::ptr_eq(
        &decoded.images[0].image.rgba,
        &decoded.images[1].image.rgba
    ));

    // Binary CBOR view framing avoids Base64 expansion while remaining valid over 64 MiB.
    let mut binary_bytes = Vec::new();
    crate::session_wire::write_view_with(
        &mut binary_bytes,
        &encoded,
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    crate::session_wire::write_with(
        &mut binary_bytes,
        &crate::session_wire::Request::List,
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    assert!(
        binary_bytes.len() < bytes.len(),
        "binary framing ({}) should be smaller than JSON Base64 ({})",
        binary_bytes.len(),
        bytes.len()
    );
    let mut binary_wire = binary_bytes.as_slice();
    let binary_decoded: WireFrame = crate::session_wire::read_view_with(
        &mut binary_wire,
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    assert!(matches!(
        crate::session_wire::read_with(&mut binary_wire, crate::session_wire::WireCodec::Binary)
            .unwrap(),
        crate::session_wire::Request::List
    ));
    assert!(binary_wire.is_empty());
    let binary_decoded = binary_decoded.into_frame().unwrap();
    assert_eq!(&binary_decoded.images[0].image.rgba[..], &rgba[..]);

    // A legacy viewer advertises no large-view support. It still receives
    // the pane and text using the original envelope and pixel representation.
    use crate::session_wire::{PaneFrame, Reply, Snapshot, read, write_legacy_view};
    let reply = Reply::Snapshot(Snapshot {
        surfaces: Vec::new(),
        legacy_webview_offer: false,
        dormant: vec![],
        revision: 1,
        layout_revision: 1,
        grid: (frame.cols, frame.rows),
        active: 0,
        tab: 0,
        tabs: 1,
        labels: Vec::new(),
        panes: vec![PaneFrame {
            id: 0,
            rect: [0, 0, frame.cols, frame.rows],
            frame: encoded,
            history_rows: 0,
            screen_revision: None,
        }],
        scroll_ack: None,
        shell_events: Vec::new(),
    });
    let mut legacy = Vec::new();
    write_legacy_view(&mut legacy, reply, |view| view).unwrap();
    let Reply::Snapshot(mut received) = read(&mut legacy.as_slice()).unwrap() else {
        panic!("expected legacy snapshot")
    };
    let received = received.panes.pop().unwrap().frame.into_frame().unwrap();
    assert_eq!(received.cells, frame.cells);
    assert!(received.images.is_empty());
}
