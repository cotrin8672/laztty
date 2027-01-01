pub mod delta;
use super::*;
use laztty_display::{
    Cell, CursorShape, Image, ImageLayer, ImagePlacement, SmolStr, Underline, UnderlineStyle,
};

pub fn frame() -> Frame {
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
        row_delta: None,
        next_image_frame: Some(Instant::now()),
    }
}

impl WireFrame {
    pub fn cell_delta_base_for_test(&self) -> Option<u64> {
        self.cell_delta.as_ref().map(|delta| delta.base)
    }
}

/// Drive the production view lane for frame fixtures without any page pushes.
pub fn write_test_view(
    out: &mut impl std::io::Write,
    value: &impl serde::Serialize,
    codec: crate::WireCodec,
) -> anyhow::Result<()> {
    crate::write_window(&std::sync::Mutex::new(out), codec, crate::Lane::View, value)
}
pub fn read_test_view<T: serde::de::DeserializeOwned>(
    input: &mut impl std::io::Read,
    codec: crate::WireCodec,
) -> anyhow::Result<T> {
    crate::WindowReader::default().read::<T, ()>(
        input,
        codec,
        |_| false,
        |_| anyhow::bail!("unexpected push in frame fixture"),
    )
}
