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
        crate::session_wire::read_with::<WireFrame>(
            &mut binary_bytes.as_slice(),
            crate::session_wire::WireCodec::Binary
        )
        .is_err(),
        "a >64MiB image must use the bounded, streamed view path"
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
    assert_eq!(binary_decoded.images.len(), 2);
    assert_eq!(&binary_decoded.images[0].image.rgba[..], &rgba[..]);
    assert!(Arc::ptr_eq(
        &binary_decoded.images[0].image.rgba,
        &binary_decoded.images[1].image.rgba
    ));
}
