use super::*;

#[test]
fn blank_cell_preserves_colors_and_is_an_unstyled_single_column() {
    let fg = Rgb { r: 1, g: 2, b: 3 };
    let bg = Rgb { r: 4, g: 5, b: 6 };
    for default_background in [true, false] {
        let cell = Cell::blank(fg, bg, default_background);
        assert_eq!(
            (cell.fg, cell.bg, cell.default_background),
            (fg, bg, default_background)
        );
        assert!(cell.text.is_empty() && cell.underline.is_none());
        assert!(!cell.bold && !cell.italic && !cell.strikeout);
        assert!(!cell.wide && !cell.wide_spacer);
    }
}

#[test]
fn updating_user_vars_preserves_published_frames_and_rejects_unbounded_input() {
    let mut current = Arc::new(
        UserVars::from_entries((0..UserVars::MAX_KEYS).map(|i| (i.to_string(), "a".into())))
            .unwrap(),
    );
    let published = Arc::clone(&current);

    UserVars::update(&mut current, "0", "a");
    UserVars::update(&mut current, "0", &"x".repeat(UserVars::MAX_VALUE + 1));
    UserVars::update(&mut current, "new", "b");
    UserVars::remove(&mut current, "missing");
    assert!(Arc::ptr_eq(&current, &published));

    UserVars::update(&mut current, "0", "b");
    assert_eq!(current.iter().next().unwrap().1, "b");
    assert_eq!(published.iter().next().unwrap().1, "a");
    UserVars::remove(&mut current, "0");
    UserVars::update(&mut current, "invalid=name", "b");
    assert_eq!(current.iter().count(), UserVars::MAX_KEYS - 1);
    assert_eq!(published.iter().count(), UserVars::MAX_KEYS);
}

#[test]
fn old_placements_keep_their_layer_and_only_scroll_when_not_fixed() {
    let mut view: WebviewPlacement = serde_json::from_str(
        r#"{"id":"0123456789abcdef0123456789abcdef","col":0,"row":-1,"cols":3,"rows":1}"#,
    )
    .unwrap();
    assert_eq!(
        InlineTicket::parse(view.id.as_bytes()).unwrap().as_str(),
        view.id
    );
    assert_eq!(view.zindex, -1);
    assert!(!view.candidate(80, 24, false));
    assert!(view.candidate(80, 24, true));
    assert!(view.intersects((80, 24), (8, 16), 0.5));
    view.viewport_fixed = true;
    assert!(!view.candidate(80, 24, true));
    assert!(!view.intersects((80, 24), (8, 16), 0.5));
}

#[test]
fn clipping_a_sized_glyph_keeps_its_origin_and_visible_spans() {
    let mut glyph = SizedText {
        origin: [-1, -1],
        size: [3, 3],
        fraction: [1, 1],
        align: [0, 0],
        text: "界".into(),
        clips: vec![SizedTextClip {
            offset: [0, 0],
            size: [3, 3],
        }],
    };
    let visible = vec![0..=1, 4..=5];
    assert_eq!(glyph.spans(4, 2).collect::<Vec<_>>(), visible);
    glyph.clip_to([0, 0, 4, 2]);
    assert_eq!(glyph.origin, [-1, -1]);
    assert_eq!(
        glyph.clips,
        [SizedTextClip {
            offset: [1, 1],
            size: [2, 2]
        }]
    );
    assert_eq!(glyph.spans(4, 2).collect::<Vec<_>>(), visible);
    glyph.clip_to([2, 0, 4, 2]);
    assert!(glyph.clips.is_empty());
}

#[test]
fn color_scaling_clamps_channels_independently() {
    let color = Rgb {
        r: 200,
        g: 65,
        b: 1,
    };
    assert_eq!(
        color * 2.,
        Rgb {
            r: 255,
            g: 130,
            b: 2
        }
    );
    assert_eq!(color * -1., Rgb::default());
}
