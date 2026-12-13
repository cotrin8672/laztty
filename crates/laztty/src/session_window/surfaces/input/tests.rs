use super::*;
use crate::{surface_host::Frame, webview::Placement};
use laztty_surface::CellSize;
use windows::Win32::Foundation::RECT;

#[test]
fn clipped_shared_view_uses_full_origin_and_scales_into_host_pixels() {
    let target = Target {
        id: (1, 5),
        form: true,
        size: (200, 120),
        caret: None,
        focused: false,
        placement: Placement {
            bounds: RECT {
                left: 10,
                top: -20,
                right: 110,
                bottom: 40,
            },
            clip: RECT {
                left: 0,
                top: 20,
                right: 90,
                bottom: 60,
            },
        },
    };
    let hit = target.point(POINT { x: 60, y: 10 }, false).unwrap();
    assert_eq!((hit.x, hit.y), (100, 60));
    let clipped = POINT { x: 105, y: 20 };
    assert!(target.point(clipped, false).is_none());
    assert_eq!(target.point(clipped, true).unwrap().x, 190);
}

#[test]
fn form_and_socket_project_separate_anchors_and_preserve_alpha() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut pixels = Vec::new();
    let mut writer = png::Encoder::new(&mut pixels, 1, 1);
    writer.set_color(png::ColorType::Rgba);
    writer
        .write_header()
        .unwrap()
        .write_image_data(&[55, 44, 33, 22])
        .unwrap();
    let wire = |id, instance| crate::session_wire::Surface {
        pane: 1,
        id,
        instance,
        interactive: true,
        focused: false,
        size: CellSize { rows: 2, cols: 3 },
        frame: Frame {
            width: 1,
            height: 1,
            png: STANDARD.encode(&pixels),
            caret: None,
        },
    };
    let mut broken = wire(3, None);
    broken.frame.png = "not a PNG".into();
    let docs = super::super::decode(
        vec![wire(1, None), broken, wire(2, Some("web".into()))],
        None,
    );
    let mut frame = crate::session_frame::test_frame();
    assert!(docs.iter().all(|doc| doc.accepts_input(true)));
    assert!(!docs.iter().any(|doc| doc.accepts_input(false)));
    frame.webviews = vec![laztty_core::WebviewPlacement {
        id: "web".into(),
        row: -1,
        col: 2,
        rows: 2,
        cols: 3,
    }];
    frame.inline_anchor = Some(laztty_core::InlineAnchor::Positioned { row: 1, col: 0 });
    frame.images.clear();
    for doc in docs {
        doc.append(&mut frame, (8, 16));
    }
    assert_eq!(frame.images.len(), 2);
    assert_eq!(frame.images[0].row, -1);
    assert_eq!(frame.images[0].size, [24, 32]);
    assert_eq!(frame.images[1].row, 1);
    assert_eq!(&*frame.images[1].image.rgba, &[55, 44, 33, 22]);
}
