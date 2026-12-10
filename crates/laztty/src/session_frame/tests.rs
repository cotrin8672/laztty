use super::*;
use laztty_core::{
    Cell, CursorShape, Image, ImageLayer, ImagePlacement, ProgressState, Underline, UnderlineStyle,
};
use serde_json::{Value, json};

pub(crate) fn frame() -> Frame {
    let blank = Cell {
        text: String::new(),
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
        inline_anchor: Some(InlineAnchor::Positioned { col: 2, row: -3 }),
        webviews: vec![WebviewPlacement {
            id: "0123456789abcdef0123456789abcdef".into(),
            col: 1,
            row: -1,
            cols: 2,
            rows: 2,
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

    // A legacy viewer advertises no large-view support. It still receives
    // the pane and text using the original envelope and pixel representation.
    use crate::session_wire::{PaneFrame, Reply, Snapshot, read, write_legacy_view};
    let reply = Reply::Snapshot(Snapshot {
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
