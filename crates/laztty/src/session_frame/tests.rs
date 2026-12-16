mod delta;

use super::*;
use laztty_core::{
    Cell, CursorShape, Image, ImageLayer, ImagePlacement, ProgressState, SmolStr, Underline,
    UnderlineStyle,
};
use serde_json::{Value, json};

pub(crate) fn frame() -> Frame {
    let blank = Cell {
        text: SmolStr::default(),
        fg: Rgb {
            r: 230,
            g: 212,
            b: 201,
        },
        bg: Rgb {
            r: 12,
            g: 25,
            b: 65,
        },
        default_background: true,
        bold: false,
        italic: false,
        underline: None,
        strikeout: false,
        wide: false,
        wide_spacer: false,
    };
    let decorated = Cell {
        text: "e\u{301}".into(),
        default_background: false,
        bold: true,
        italic: true,
        underline: Some(Underline {
            style: UnderlineStyle::Curly,
            color: Some(blank.bg),
        }),
        strikeout: true,
        ..blank.clone()
    };
    let wide = Cell {
        text: "👩\u{200d}💻".into(),
        wide: true,
        ..blank.clone()
    };
    let spacer = Cell {
        wide_spacer: true,
        ..blank.clone()
    };
    let image = ImagePlacement {
        image: Image {
            id: 6,
            generation: 27,
            width: 1,
            height: 2,
            rgba: Arc::from([0, 255, 1, 254, 2, 253, 3, 252]),
        },
        layer: ImageLayer::BelowText,
        z: -3,
        col: -2,
        row: -1,
        offset: [4, 5],
        size: [6, 7],
        source: [0, 0, 1, 2],
    };
    Frame {
        selection: [0..=1, 3..=3].into(),
        cursor_fg: blank.bg,
        cursor_bg: blank.fg,
        cursor_border: Rgb { r: 1, g: 2, b: 3 },
        cols: 3,
        rows: 2,
        cells: std::sync::Arc::new(vec![
            wide,
            spacer,
            blank.clone(),
            decorated.clone(),
            blank.clone(),
            blank.clone(),
        ]),
        preceding: Some(PrecedingRow {
            cursor: None,
            cells: vec![decorated, blank.clone(), blank.clone()],
            selection: std::iter::once(0..=0).collect(),
        }),
        cursor: Some(Cursor {
            col: 2,
            row: 1,
            shape: CursorShape::Beam,
            blinking: true,
        }),
        extra_cursors: Vec::new(),
        input_position: Some((2, 1)),
        title: "Title 日".into(),
        user_vars: Default::default(),
        progress: None,
        directory: Some(Arc::from("C:\\Users\\shell")),
        scroll_offset: 217,
        scroll_fraction: 0.25,
        default_fg: blank.fg,
        default_bg: blank.bg,
        modes: Modes {
            app_cursor: true,
            bracketed_paste: true,
            alternate_screen: false,
            alternate_scroll: true,
            focus_reporting: true,
            mouse_reporting: true,
        },
        webviews: vec![WebviewPlacement {
            id: "0123456789abcdef0123456789abcdef".into(),
            col: 1,
            row: -1,
            cols: 2,
            rows: 2,
            ..Default::default()
        }],
        sized_text: Vec::new(),
        images: vec![
            image.clone(),
            ImagePlacement {
                col: 1,
                z: 4,
                ..image
            },
        ],
        next_image_frame: Some(Instant::now()),
    }
}

fn encode(frame: &Frame) -> WireFrame {
    let mut remaining = laztty_core::MAX_FRAME_IMAGE_BYTES;
    WireFrame::from_frame(frame, &mut remaining).unwrap()
}

fn wire_value() -> Value {
    serde_json::to_value(encode(&frame())).unwrap()
}

fn decode(value: Value) -> Result<Frame> {
    serde_json::from_value::<WireFrame>(value)?.into_frame()
}

#[test]
fn signed_webview_columns_roundtrip_only_if_they_can_intersect() {
    let mut original = frame();
    original.webviews[0].col = -1;
    let decoded = encode(&original).into_frame().unwrap();
    assert_eq!(decoded.webviews[0].col, -1);
    let mut outside = wire_value();
    outside["webviews"][0]["col"] = Value::from(i32::MIN);
    assert!(decode(outside).is_err());
}

#[test]
fn transfers_the_full_presented_frame_with_shared_pixels() {
    let mut original = frame();
    original.extra_cursors = vec![ExtraCursor {
        col: 1,
        row: 0,
        shape: CursorShape::Underline,
        blinking: true,
        fg: Rgb {
            r: 10,
            g: 20,
            b: 30,
        },
        bg: Rgb {
            r: 40,
            g: 50,
            b: 60,
        },
        border: Rgb {
            r: 70,
            g: 80,
            b: 90,
        },
    }];
    original.progress = Some(TerminalProgress {
        state: ProgressState::Paused,
        percent: Some(37),
    });
    let frame = encode(&original);
    assert_eq!(frame.cell_count(), 9);
    assert_eq!(
        frame.text_byte_count(),
        "👩\u{200d}💻e\u{301}e\u{301}".len()
    );
    assert_eq!(frame.next_image_delay_ns, Some(0));
    let wire = serde_json::to_vec(&frame).unwrap();
    let value: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(value["images"]["assets"].as_array().unwrap().len(), 1);
    assert_eq!(value["images"]["assets"][0]["rgba"], "AP8B/gL9A/w");
    assert_eq!(value["progress"], json!({"state": "Paused", "percent": 37}));

    let mut decoded = serde_json::from_slice::<WireFrame>(&wire)
        .unwrap()
        .into_frame()
        .unwrap();
    assert!(decoded.next_image_frame.take().is_some());
    original.next_image_frame = None;
    assert_eq!(format!("{decoded:?}"), format!("{original:?}"));
    assert!(Arc::ptr_eq(
        &decoded.images[0].image.rgba,
        &decoded.images[1].image.rgba
    ));
}

#[test]
fn blank_grid_uses_a_single_cell_and_run() {
    let mut frame = frame();
    frame.cols = 220;
    frame.rows = 60;
    frame.cells = std::sync::Arc::new(vec![frame.cells[2].clone(); 220 * 60]);
    frame.preceding = None;
    frame.images.clear();
    let encoded = serde_json::to_vec(&encode(&frame)).unwrap();
    assert!(encoded.len() < 1024, "{} wire bytes", encoded.len());
    let wire: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(wire["cells"]["dictionary"].as_array().unwrap().len(), 1);
    assert_eq!(wire["cells"]["runs"].as_array().unwrap().len(), 1);
    assert!(wire.get("progress").is_none() && wire.get("extra_cursors").is_none());
    let decoded = decode(wire).unwrap();
    assert_eq!(decoded.cells, frame.cells);
    assert!(decoded.progress.is_none() && decoded.extra_cursors.is_empty());
}

#[test]
fn rejects_invalid_extra_cursors() {
    for (col, row) in [(3, 0), (0, 2)] {
        let mut value = wire_value();
        value["extra_cursors"] = json!([{
            "col": col,
            "row": row,
            "shape": "Block",
            "blinking": false,
            "fg": {"r": 0, "g": 0, "b": 0},
            "bg": {"r": 255, "g": 255, "b": 255},
            "border": {"r": 255, "g": 255, "b": 255}
        }]);
        assert!(
            decode(value)
                .unwrap_err()
                .to_string()
                .contains("extra cursor")
        );
    }
}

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
    let encoded = encode(&frame);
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

#[test]
fn rejects_invalid_cells_selections_and_image_references() {
    for (pointer, corrupt) in [
        ("/cols", json!(0)),
        ("/selection", json!([[0, 4], [2, 3]])),
        ("/cells/runs", json!([1048575])),
        ("/cells/runs", json!([u64::MAX])),
        ("/cells/runs", json!([])),
        ("/cells/text_bytes", json!(99)),
        ("/cells/dictionary/0/3", json!(255)),
        ("/images/assets/0/rgba", json!("AQ")),
        ("/images/placements/0/asset", json!(1)),
        ("/images/placements/0/source", json!([u32::MAX, 0, 1, 2])),
    ] {
        let mut value = wire_value();
        *value.pointer_mut(pointer).unwrap() = corrupt;
        assert!(decode(value).is_err(), "{pointer}");
    }
}

#[test]
fn rejects_a_small_message_that_would_expand_into_too_much_text() {
    let mut value = wire_value();
    value["cols"] = json!(180);
    value["rows"] = json!(100);
    value["preceding_selection"] = Value::Null;
    // One 1 KiB grapheme referenced by 18,000 cells exceeds the text budget.
    value["cells"]["dictionary"][0][0] = json!("x".repeat(1024));
    value["cells"]["runs"] = json!([(18_000u64 - 1) << 20]);
    value["cells"]["text_bytes"] = json!(MAX_FRAME_TEXT_BYTES);
    let bytes = serde_json::to_vec(&value).unwrap();
    assert!(bytes.len() < 8192);
    let wire: WireFrame = serde_json::from_slice(&bytes).unwrap();
    let error = wire.into_frame().unwrap_err();
    assert_eq!(error.to_string(), "terminal grid text exceeds wire limit");
}

#[test]
fn deserialization_enforces_sequence_and_string_limits() {
    assert!(serde_json::from_str::<BoundedVec<u16, 2>>("[1,2]").is_ok());
    assert!(serde_json::from_str::<BoundedVec<u16, 2>>("[1,2,3]").is_err());
    assert!(serde_json::from_str::<BoundedText<3>>("\"日\"").is_ok());
    assert!(serde_json::from_str::<BoundedText<3>>("\"日本\"").is_err());
}

#[test]
fn sized_text_transfers_visible_parts_and_validates_clip_bounds() {
    use laztty_core::{SizedText, SizedTextClip};
    let mut original = frame();
    original.sized_text.push(SizedText {
        origin: [-1, -1],
        size: [2, 2],
        fraction: [2, 3],
        align: [2, 1],
        text: "AB".into(),
        clips: vec![SizedTextClip {
            offset: [1, 1],
            size: [1, 1],
        }],
    });
    let wire = encode(&original);
    let mut json = serde_json::to_value(&wire).unwrap();
    assert_eq!(
        decode(json.clone()).unwrap().sized_text,
        original.sized_text
    );

    json["sized_text"][0]["clips"][0]["offset"] = json!([0, 1]);
    assert!(
        decode(json)
            .unwrap_err()
            .to_string()
            .contains("clip outside frame")
    );
}

#[test]
fn rejects_out_of_range_progress() {
    let mut value = wire_value();
    value["progress"] = json!({"state": "Normal", "percent": 101});
    assert!(
        decode(value)
            .unwrap_err()
            .to_string()
            .contains("percentage")
    );
}

#[test]
fn reuses_encoded_cells_without_reusing_presentation_or_budgets() {
    let mut source = frame();
    source.next_image_frame = None;
    let mut budget = CELL_CACHE_BYTES;
    let original = encode(&source);
    let cached = original
        .cache_encoded_cells(source.clone(), None, &mut budget)
        .unwrap();
    assert!(budget < CELL_CACHE_BYTES);

    source.title = "new title".into();
    source.scroll_fraction = 0.75;
    source.selection.clear();
    source.cursor = None;
    let mut image_budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let reused = WireFrame::encode(&source, &mut image_budget, Some(&cached)).unwrap();
    assert!(reused.cells.shares_runs(&original.cells));
    assert_eq!(
        serde_json::to_vec(&reused).unwrap(),
        serde_json::to_vec(&encode(&source)).unwrap()
    );
    assert_eq!(image_budget, laztty_core::MAX_FRAME_IMAGE_BYTES - 8);
    let mut small_budget = 7;
    let omitted = WireFrame::encode(&source, &mut small_budget, Some(&cached)).unwrap();
    assert!(omitted.cells.shares_runs(&original.cells));
    assert_eq!(omitted.image_byte_count(), 0);
    assert_eq!(small_budget, 7);
    assert_eq!(
        serde_json::to_vec(&omitted).unwrap(),
        serde_json::to_vec(&WireFrame::encode(&source, &mut 7, None).unwrap()).unwrap()
    );
    let mut invalid = source.clone();
    invalid.images[0].image.height += 1;
    assert_eq!(
        WireFrame::encode(&invalid, &mut image_budget, Some(&cached))
            .err()
            .unwrap()
            .to_string(),
        WireFrame::encode(&invalid, &mut image_budget, None)
            .err()
            .unwrap()
            .to_string()
    );

    source.preceding.as_mut().unwrap().cells[0].italic = false;
    let changed = WireFrame::encode(&source, &mut image_budget, Some(&cached)).unwrap();
    assert!(!changed.cells.shares_runs(&original.cells));
    assert_eq!(
        serde_json::to_vec(&changed).unwrap(),
        serde_json::to_vec(&encode(&source)).unwrap()
    );
    assert!(
        changed
            .cache_encoded_cells(source.clone(), Some(cached), &mut 1)
            .is_none()
    );
    let mut cached_budget = 64 << 20;
    let fresh_cached = original
        .cache_encoded_cells(source.clone(), None, &mut cached_budget)
        .expect("cached entry");
    let mut mutated = source;
    mutated.cells_mut()[0].text = "Z".into();
    assert_ne!(fresh_cached.viewport_for_test(), mutated.cells.as_slice());
}

#[test]
fn wire_image_cache_hits_evicts_and_rejects_mismatches() {
    use crate::session_frame::images::{WireImageMetaCache, WireImagePixelCache, WireImageSent};

    let mut base = frame();
    let original_rgba: Arc<[u8]> = Arc::from(vec![0x5Au8; 32 * 32 * 4]);
    for placement in &mut base.images {
        placement.image.width = 32;
        placement.image.height = 32;
        placement.image.rgba = original_rgba.clone();
        placement.size = [32, 32];
        placement.source = [0, 0, 32, 32];
    }
    let img_bytes = original_rgba.len();
    let mut server_meta = WireImageMetaCache::default();
    let mut client_pixels = WireImagePixelCache::default();
    let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;

    // Frame 1: unconfirmed cache sends full pixels and reports sent_assets.
    let mut sent_assets = Vec::new();
    let wire1 = WireFrame::encode_with_cache(
        &base,
        &mut budget,
        None,
        Some(&server_meta),
        &mut sent_assets,
    )
    .unwrap();
    assert_eq!(sent_assets.len(), 1);
    assert_eq!(wire1.image_byte_count(), img_bytes);

    // Frame 2 BEFORE rev confirmation still sends full pixels (unconfirmed rollback safety).
    let mut budget2 = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let mut sent2 = Vec::new();
    let wire_unconfirmed =
        WireFrame::encode_with_cache(&base, &mut budget2, None, Some(&server_meta), &mut sent2)
            .unwrap();
    assert_eq!(wire_unconfirmed.image_byte_count(), img_bytes);

    // Client receives Frame 1 and populates WireImagePixelCache; server confirms rev 1.
    let mut wire1_cbor = Vec::new();
    crate::session_wire::write_view_with(
        &mut wire1_cbor,
        &wire1,
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    let mut wire1_decoded: WireFrame = crate::session_wire::read_view_with(
        &mut wire1_cbor.as_slice(),
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    wire1_decoded
        .resolve_image_cache(&mut client_pixels)
        .unwrap();
    assert_eq!(client_pixels.len(), 1);
    server_meta.touch_or_confirm(&sent_assets);

    // Frame 3 after confirmation omits pixel payload (`cached: true`), shrinking CBOR size,
    // and client hydrates the identical Arc<[u8]> pixels.
    let mut budget3 = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let mut sent3 = Vec::new();
    let wire3 =
        WireFrame::encode_with_cache(&base, &mut budget3, None, Some(&server_meta), &mut sent3)
            .unwrap();
    assert_eq!(wire3.image_byte_count(), 0);
    assert_eq!(budget3, laztty_core::MAX_FRAME_IMAGE_BYTES - img_bytes);
    let mut wire3_cbor = Vec::new();
    crate::session_wire::write_view_with(
        &mut wire3_cbor,
        &wire3,
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    assert!(wire3_cbor.len() < wire1_cbor.len());
    let mut wire3_decoded: WireFrame = crate::session_wire::read_view_with(
        &mut wire3_cbor.as_slice(),
        crate::session_wire::WireCodec::Binary,
    )
    .unwrap();
    wire3_decoded
        .resolve_image_cache(&mut client_pixels)
        .unwrap();
    let restored = wire3_decoded.into_frame().unwrap();
    assert_eq!(restored.images.len(), base.images.len());
    assert_eq!(&restored.images[0].image.rgba[..], &original_rgba[..]);

    // Missing generation on client must error instead of producing corrupt pixels.
    let mut mismatch_budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let mut mismatch_sent = Vec::new();
    let mut mismatched = WireFrame::encode_with_cache(
        &base,
        &mut mismatch_budget,
        None,
        Some(&server_meta),
        &mut mismatch_sent,
    )
    .unwrap();
    assert!(
        mismatched
            .resolve_image_cache(&mut WireImagePixelCache::default())
            .is_err()
    );

    // Eviction boundary (> 512 entries): pushing 520 distinct images keeps server/client coherent.
    let mut large_meta = WireImageMetaCache::default();
    let mut large_pixels = WireImagePixelCache::default();
    for id in 100..620u32 {
        let mut f = frame();
        f.images.truncate(1);
        f.images[0].image = Image {
            id,
            generation: 1,
            width: 1,
            height: 1,
            rgba: Arc::from([id as u8, 2, 3, 255]),
        };
        f.images[0].size = [1, 1];
        f.images[0].source = [0, 0, 1, 1];
        let mut b = laztty_core::MAX_FRAME_IMAGE_BYTES;
        let mut sent = Vec::new();
        let mut w =
            WireFrame::encode_with_cache(&f, &mut b, None, Some(&large_meta), &mut sent).unwrap();
        w.resolve_image_cache(&mut large_pixels).unwrap();
        large_meta.touch_or_confirm(&sent);
    }
    assert_eq!(large_pixels.len(), 512);
    assert!(!large_meta.contains(100, 1, 1, 1, 4));
    assert!(large_meta.contains(619, 1, 1, 1, 4));
    let _: WireImageSent = sent_assets[0];
}

#[test]
fn two_phase_image_cache_protects_oldest_cached_asset_across_panes_and_bounds_lru_queue() {
    use crate::session_frame::images::{WireImageMetaCache, WireImagePixelCache};

    let mut meta = WireImageMetaCache::default();
    let mut pixels = WireImagePixelCache::default();
    let make_frame = |id: u32| {
        let mut f = frame();
        f.images.truncate(1);
        f.images[0].image = Image {
            id,
            generation: 1,
            width: 1,
            height: 1,
            rgba: Arc::from([(id & 0xFF) as u8, ((id >> 8) & 0xFF) as u8, 3, 255]),
        };
        f.images[0].size = [1, 1];
        f.images[0].source = [0, 0, 1, 1];
        f
    };

    // Fill cache to capacity (512). id=0 is the oldest LRU entry; id=1 is second-oldest.
    for id in 0..512u32 {
        let f = make_frame(id);
        let mut b = laztty_core::MAX_FRAME_IMAGE_BYTES;
        let mut sent = Vec::new();
        let mut w = WireFrame::encode_with_cache(&f, &mut b, None, Some(&meta), &mut sent).unwrap();
        w.resolve_image_cache(&mut pixels).unwrap();
        meta.touch_or_confirm(&sent);
    }
    assert_eq!(pixels.len(), 512);

    // Multi-pane snapshot where Pane 0 has a brand-new image (id=999, uncached) BEFORE Pane 1,
    // which still shows the oldest cached image (id=0, cached=true).
    let f_new = make_frame(999);
    let f_oldest = make_frame(0);
    let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let mut sent = Vec::new();
    let mut pane0 =
        WireFrame::encode_with_cache(&f_new, &mut budget, None, Some(&meta), &mut sent).unwrap();
    let mut pane1 =
        WireFrame::encode_with_cache(&f_oldest, &mut budget, None, Some(&meta), &mut sent).unwrap();
    assert_eq!(pane0.image_byte_count(), 4);
    assert_eq!(pane1.image_byte_count(), 0);

    // Client runs two-phase resolution across both panes: touch cached first, then commit uncached.
    pane0.touch_cached_images(&mut pixels).unwrap();
    pane1.touch_cached_images(&mut pixels).unwrap();
    pane0.commit_uncached_images(&mut pixels).unwrap();
    pane1.commit_uncached_images(&mut pixels).unwrap();
    meta.touch_or_confirm(&sent);

    assert_eq!(pixels.len(), 512);
    assert!(
        meta.contains(0, 1, 1, 1, 4),
        "oldest active asset must survive"
    );
    assert!(
        !meta.contains(1, 1, 1, 1, 4),
        "second-oldest unused asset evicted"
    );
    assert!(meta.contains(999, 1, 1, 1, 4), "new asset cached");
    assert_eq!(
        &pane1.into_frame().unwrap().images[0].image.rgba[..],
        &make_frame(0).images[0].image.rgba[..]
    );

    // Verify touching a static cached image 2,000 times keeps id=0 newer than id=2.
    for _ in 0..2_000 {
        let mut b = laztty_core::MAX_FRAME_IMAGE_BYTES;
        let mut loop_sent = Vec::new();
        let mut w =
            WireFrame::encode_with_cache(&f_oldest, &mut b, None, Some(&meta), &mut loop_sent)
                .unwrap();
        w.touch_cached_images(&mut pixels).unwrap();
        w.commit_uncached_images(&mut pixels).unwrap();
        meta.touch_or_confirm(&loop_sent);
    }

    let cached_wire = |id: u32, meta: &WireImageMetaCache| {
        let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
        let mut sent = Vec::new();
        WireFrame::encode_with_cache(&make_frame(id), &mut budget, None, Some(meta), &mut sent)
            .unwrap()
    };
    let mut cached_id2 = cached_wire(2, &meta);
    assert_eq!(cached_id2.image_byte_count(), 0);

    let f_newest = make_frame(1000);
    let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let mut inserted_sent = Vec::new();
    let mut inserted = WireFrame::encode_with_cache(
        &f_newest,
        &mut budget,
        None,
        Some(&meta),
        &mut inserted_sent,
    )
    .unwrap();
    inserted.resolve_image_cache(&mut pixels).unwrap();
    meta.touch_or_confirm(&inserted_sent);
    assert_eq!(pixels.len(), 512);

    let mut survivor_id0 = cached_wire(0, &meta);
    assert_eq!(
        survivor_id0.image_byte_count(),
        0,
        "id=0 must survive eviction on the server"
    );
    assert_eq!(
        cached_wire(2, &meta).image_byte_count(),
        4,
        "id=2 must be evicted on the server"
    );
    survivor_id0.resolve_image_cache(&mut pixels).unwrap();
    assert!(
        cached_id2.resolve_image_cache(&mut pixels).is_err(),
        "id=2 must be evicted on the client"
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

    #[test]
    fn wire_frame_binary_and_json_roundtrips_preserve_exact_frame(
        cols in 2u16..=20,
        rows in 2u16..=10,
        has_preceding in proptest::bool::ANY,
        text_a in "[a-z0-9 ]{0,4}",
        text_b in "e\u{301}|[A-Z]{0,2}",
        r in 0u8..=255,
        g in 0u8..=255,
        b in 0u8..=255,
        bold in proptest::bool::ANY,
        italic in proptest::bool::ANY,
        percent in proptest::option::of(0u8..=100),
        scroll_offset in 0usize..=500,
        img_w in 1u32..=8,
        img_h in 1u32..=8,
        pixel_seed in 0u8..=255,
    ) {
        use crate::session_wire::{WireCodec, read_view_with, write_view_with};
        use laztty_core::{PrecedingRow, TerminalProgress};

        let cell_a = Cell {
            text: text_a.into(),
            fg: Rgb { r, g, b },
            bg: Rgb { r: 255 - r, g: 255 - g, b: 255 - b },
            default_background: false,
            bold,
            italic,
            underline: Some(Underline {
                style: UnderlineStyle::Single,
                color: Some(Rgb { r: 10, g: 20, b: 30 }),
            }),
            strikeout: !bold,
            wide: false,
            wide_spacer: false,
        };
        let cell_b = Cell {
            text: text_b.into(),
            fg: Rgb { r: 250, g: 240, b: 230 },
            bg: Rgb { r: 1, g: 2, b: 3 },
            default_background: true,
            bold: false,
            italic: false,
            underline: None,
            strikeout: false,
            wide: false,
            wide_spacer: false,
        };
        let total = usize::from(cols) * usize::from(rows);
        let cells: Vec<Cell> = (0..total)
            .map(|i| if i % 3 == 0 { cell_a.clone() } else { cell_b.clone() })
            .collect();
        let preceding = has_preceding.then(|| PrecedingRow {
            cursor: None,
            cells: vec![cell_a.clone(); usize::from(cols)],
            selection: std::iter::once(0..=usize::from(cols.saturating_sub(1))).collect(),
        });
        let rgba: Vec<u8> = (0..(img_w * img_h * 4))
            .map(|i| pixel_seed.wrapping_add(i as u8))
            .collect();
        let mut original = frame();
        original.cols = cols;
        original.rows = rows;
        original.selection = std::iter::once(0..=usize::from(cols.min(2) - 1)).collect();
        original.cells = cells.into();
        original.preceding = preceding;
        original.progress = percent.map(|p| TerminalProgress {
            state: ProgressState::Normal,
            percent: Some(p),
        });
        original.scroll_offset = scroll_offset;
        original.input_position = Some((0, 0));
        original.cursor = Some(laztty_core::Cursor {
            col: 0,
            row: 0,
            shape: CursorShape::Block,
            blinking: italic,
        });
        original.extra_cursors.clear();
        original.sized_text.clear();
        original.images = vec![ImagePlacement {
            image: Image {
                id: 99,
                generation: 42,
                width: img_w,
                height: img_h,
                rgba: Arc::from(rgba),
            },
            layer: ImageLayer::AboveText,
            z: 1,
            col: 0,
            row: 0,
            offset: [0, 0],
            size: [img_w, img_h],
            source: [0, 0, img_w, img_h],
        }];

        let mut remaining = laztty_core::MAX_FRAME_IMAGE_BYTES;
        let wire = WireFrame::encode(&original, &mut remaining, None).unwrap();

        let mut json_wire = Vec::new();
        write_view_with(&mut json_wire, &wire, WireCodec::Json).unwrap();
        let mut cbor_wire = Vec::new();
        write_view_with(&mut cbor_wire, &wire, WireCodec::Binary).unwrap();
        proptest::prop_assert!(cbor_wire.len() < json_wire.len());

        let json_decoded = read_view_with::<WireFrame>(&mut json_wire.as_slice(), WireCodec::Json)
            .unwrap()
            .into_frame()
            .unwrap();
        let cbor_decoded =
            read_view_with::<WireFrame>(&mut cbor_wire.as_slice(), WireCodec::Binary)
                .unwrap()
                .into_frame()
                .unwrap();

        proptest::prop_assert_eq!(&cbor_decoded.cells, &original.cells);
        proptest::prop_assert_eq!(&json_decoded.cells, &cbor_decoded.cells);
        proptest::prop_assert_eq!(cbor_decoded.cols, original.cols);
        proptest::prop_assert_eq!(cbor_decoded.rows, original.rows);
        proptest::prop_assert_eq!(cbor_decoded.scroll_offset, original.scroll_offset);
        proptest::prop_assert_eq!(cbor_decoded.selection, original.selection);
        proptest::prop_assert_eq!(
            &cbor_decoded.images[0].image.rgba[..],
            &original.images[0].image.rgba[..]
        );
    }
}

#[test]
fn heap_cell_text_roundtrips_and_storage_counts_only_heap_text() {
    let long = "e\u{301}".repeat(12);
    assert!(long.len() > 23);
    let mut original = frame();
    let template = original.cells[2].clone();
    original.cells = std::sync::Arc::new(vec![
        Cell {
            text: SmolStr::new(&long),
            ..template.clone()
        };
        6
    ]);
    original.preceding = None;
    original.images.clear();
    original.next_image_frame = None;

    let inline = vec![template; 1];
    assert_eq!(
        cell_storage(&inline),
        inline.capacity() * std::mem::size_of::<Cell>()
    );
    let heap = vec![
        Cell {
            text: SmolStr::new(&long),
            ..original.cells[0].clone()
        };
        1
    ];
    assert_eq!(
        cell_storage(&heap),
        heap.capacity() * std::mem::size_of::<Cell>() + long.len()
    );

    let wire = encode(&original);
    assert_eq!(wire.text_byte_count(), long.len() * 6);
    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(json["cells"]["dictionary"][0][0], long.as_str());
    let decoded = wire.into_frame().unwrap();
    assert_eq!(decoded.cells, original.cells);
}

#[test]
fn packed_binary_cell_table_rejects_corrupt_payloads() {
    use crate::session_wire::{WireCodec, read_view_with, write_view_with};

    // Start from a valid CBOR-serialized WireFrame containing packed CellTable bytes,
    // verify roundtrip with all underline styles, and mutate the packed cell blob to confirm rejection.
    let mut source = frame();
    source.next_image_frame = None;
    source.images.clear();
    let mut cells = (*source.cells).clone();
    cells[1].underline = Some(Underline {
        style: UnderlineStyle::Dashed,
        color: None,
    });
    cells[2].underline = Some(Underline {
        style: UnderlineStyle::Dotted,
        color: Some(Rgb { r: 9, g: 8, b: 7 }),
    });
    source.cells = Arc::new(cells);
    let mut budget = laztty_core::MAX_FRAME_IMAGE_BYTES;
    let wire = WireFrame::encode(&source, &mut budget, None).unwrap();

    let mut cbor = Vec::new();
    write_view_with(&mut cbor, &wire, WireCodec::Binary).unwrap();
    let decoded = read_view_with::<WireFrame>(&mut cbor.as_slice(), WireCodec::Binary)
        .unwrap()
        .into_frame()
        .unwrap();
    assert_eq!(decoded.cells, source.cells);

    // Corrupt packed CellRuns byte payloads directly via ciborium Value mutation on the "cells" entry.
    let mut value: ciborium::Value = ciborium::from_reader(&cbor[4..]).unwrap();
    let cells_index = value
        .as_map()
        .unwrap()
        .iter()
        .position(|(k, _)| k.as_text() == Some("cells"))
        .unwrap();
    let valid_blob = value.as_map().unwrap()[cells_index]
        .1
        .as_bytes()
        .unwrap()
        .to_vec();
    assert!(valid_blob.len() > 12);

    for bad_blob in [
        Vec::new(),
        valid_blob[..valid_blob.len() - 1].to_vec(),
        {
            let mut v = valid_blob.clone();
            v.push(0x00);
            v
        },
        vec![0xFF; 12],
    ] {
        value.as_map_mut().unwrap()[cells_index].1 = ciborium::Value::Bytes(bad_blob);
        let mut bad_body = Vec::new();
        ciborium::into_writer(&value, &mut bad_body).unwrap();
        let mut framed = (bad_body.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&bad_body);
        assert!(read_view_with::<WireFrame>(&mut framed.as_slice(), WireCodec::Binary).is_err());
    }
}
