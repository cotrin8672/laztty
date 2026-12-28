//! Render the retained Rune sidebar over a terminal grid into a PNG at 150% DPI.

use laztty_display::{Cell, Frame, Modes, Rgb, SmolStr};
use laztty_render::{Renderer, UiPlacement, UiState};
use rune::{Color, Cx, El, TextStyle, col, el, row, text};
use std::sync::Arc;

const PAD: f32 = 6.0;
const ROW_H: f32 = 10.0;
const ROW_GAP: f32 = 1.0;
const METER_H: f32 = 7.0;
const SELECTED: usize = 3;

fn sidebar_view(_: &UiState, _: &mut Cx<UiState>) -> El {
    let style = TextStyle::new(8.0, 400.0).lh(ROW_H);
    let rows = (0..20).map(|index| {
        let selected = index == SELECTED;
        let fill = if selected {
            Color::srgb_u8(61, 126, 184)
        } else if index % 2 == 0 {
            Color::srgba_u8(30, 38, 50, 170)
        } else {
            Color::TRANSPARENT
        };
        row()
            .w_full()
            .h(ROW_H)
            .px(4.0)
            .radius(4.0)
            .fill(fill)
            .center_y()
            .child(
                text(format!("tab {index:02}  long title that will be elided"))
                    .font(style)
                    .color(if selected {
                        Color::WHITE
                    } else {
                        Color::srgb_u8(170, 180, 195)
                    })
                    .truncate(),
            )
    });
    let meters = (0..3).map(|index| {
        let (top, bottom) = [
            (Color::srgb_u8(40, 200, 120), Color::srgb_u8(220, 40, 80)),
            (Color::srgb_u8(60, 120, 230), Color::srgb_u8(230, 200, 60)),
            (Color::srgb_u8(200, 80, 220), Color::srgb_u8(40, 210, 220)),
        ][index];
        el().w_full().h(METER_H).radius(3.0).gradient(top, bottom)
    });
    col()
        .w_full()
        .h_full()
        .padding(PAD)
        .child(col().w_full().gap(ROW_GAP).children(rows))
        .child(col().w_full().mt(6.0).gap(3.0).children(meters))
}

fn terminal_frame(cols: u16, rows: u16, bg: Rgb, fg: Rgb) -> Frame {
    let mut cells = vec![Cell::blank(fg, bg, true); usize::from(cols) * usize::from(rows)];
    let lines = [
        (
            "laztty  ~/project",
            Rgb {
                r: 130,
                g: 190,
                b: 255,
            },
        ),
        ("$ cargo test --locked -p laztty-render", fg),
        (
            "running 57 tests",
            Rgb {
                r: 140,
                g: 210,
                b: 150,
            },
        ),
        ("test ui_layer_draws_tabs_and_meters ... ok", fg),
        ("test unchanged_frames_do_not_rebuild ... ok", fg),
        (
            "test result: ok. 57 passed",
            Rgb {
                r: 140,
                g: 210,
                b: 150,
            },
        ),
        (
            "$ _",
            Rgb {
                r: 220,
                g: 190,
                b: 120,
            },
        ),
    ];
    for (line_index, (line, color)) in lines.into_iter().enumerate() {
        if line_index >= usize::from(rows) {
            break;
        }
        for (column, ch) in line.chars().take(usize::from(cols)).enumerate() {
            let cell = &mut cells[line_index * usize::from(cols) + column];
            cell.text = SmolStr::new(ch.to_string());
            cell.fg = color;
        }
    }
    Frame {
        selection: Vec::new(),
        cursor_fg: bg,
        cursor_bg: fg,
        cursor_border: fg,
        cols,
        rows,
        cells: Arc::new(cells),
        preceding: None,
        cursor: None,
        extra_cursors: Vec::new(),
        input_position: None,
        title: String::new(),
        user_vars: Default::default(),
        directory: None,
        progress: None,
        scroll_offset: 0,
        scroll_fraction: 0.0,
        default_fg: fg,
        default_bg: bg,
        modes: Modes::default(),
        webviews: Vec::new(),
        images: Vec::new(),
        sized_text: Vec::new(),
        row_delta: None,
        next_image_frame: None,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args_os()
        .nth(1)
        .ok_or("usage: ui_layer_png <output.png>")?;
    let (width, height) = (960_u32, 600_u32);
    let scale = 1.5_f32;
    let dpi = 144_u32;
    let mut renderer = Renderer::new_offscreen(width, height, dpi, 1.0, 11.0)?;
    renderer.set_sidebar_columns(18);
    let sidebar = renderer.sidebar_width_for(width);
    let (cell_w, cell_h) = renderer.cell_size();
    let cols = ((width - sidebar) / cell_w) as u16;
    let rows = (height / cell_h) as u16;
    let bg = Rgb {
        r: 19,
        g: 23,
        b: 31,
    };
    let fg = Rgb {
        r: 216,
        g: 224,
        b: 236,
    };
    renderer.set_ui(Some(UiState::new((), sidebar_view)));
    renderer.place_ui(Some(UiPlacement {
        rect: [0, 0, sidebar, height],
        scale,
    }));
    let frame = terminal_frame(cols, rows, bg, fg);
    let rgba = renderer.render_rgba(&frame)?;
    let image = image::RgbaImage::from_raw(width, height, rgba).ok_or("invalid frame size")?;
    image.save(output)?;
    Ok(())
}
