use crate::{
    FrameOverlays, PaneBackground, PaneFocus, PositionedBackground, PositionedPane, Renderer,
    SplitLayers,
    audit::read_pixels,
    trial::{HiddenWindow, fixture},
};
use laztty_core::{Frame, Rgb};
use windows::core::{Result, w};

mod material;

type Pixels = Vec<[u8; 4]>;

const EXPLICIT: Rgb = Rgb {
    r: 191,
    g: 36,
    b: 87,
};

fn empty(cols: u16, rows: u16) -> Frame {
    let mut frame = fixture();
    frame.cols = cols;
    frame.rows = rows;
    frame
        .cells_mut()
        .truncate(usize::from(cols) * usize::from(rows));
    for cell in frame.cells_mut() {
        cell.text.clear();
        cell.wide = false;
        cell.wide_spacer = false;
    }
    frame
}

fn fill(frame: &mut Frame, index: usize, color: Rgb) {
    let cells = frame.cells_mut();
    cells[index].bg = color;
    cells[index].default_background = false;
}

fn bgra(color: Rgb) -> [u8; 4] {
    [color.b, color.g, color.r, 255]
}

fn pixel(pixels: &[[u8; 4]], width: u32, x: u32, y: u32) -> [u8; 4] {
    pixels[(y * width + x) as usize]
}

fn darker_translucent_card(base: [u8; 4], card: [u8; 4]) {
    assert!(base[3] < card[3] && card[3] < 255);
    for channel in 0..3 {
        assert!(card[channel] <= card[3]);
        assert!(
            u32::from(card[channel]) * u32::from(base[3])
                <= u32::from(base[channel]) * u32::from(card[3])
        );
    }
}

fn single_pixels(renderer: &mut Renderer, frame: &Frame) -> Result<Pixels> {
    let texture = renderer.readback_texture();
    renderer.render_to(frame, true, &texture.create_view(&Default::default()))?;
    renderer.last_texture = Some(texture);
    read_pixels(renderer)
}

#[test]
#[ignore = "requires a Windows composition device and DX12 readback"]
fn single_card_corners_alpha_and_explicit_cells() -> Result<()> {
    let window = HiddenWindow::new(w!("single pane card readback"))?;
    // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
    let mut renderer = unsafe { Renderer::new(window.0.0 as isize, 96, 0., None, 12.)? };
    let classic = empty(1, 1);
    for (opacity, expected) in [
        (1., [24, 24, 24, 255]),
        (0., [0; 4]),
        (1., [24, 24, 24, 255]),
    ] {
        renderer.set_background_opacity(opacity);
        assert_eq!(renderer.card_inset(), 0);
        assert_eq!(single_pixels(&mut renderer, &classic)?[0], expected);
    }
    renderer.set_pane_cards(true);
    renderer.show_status_line(true);
    let inset = renderer.card_inset();
    assert_eq!(inset, 14);
    assert_eq!(renderer.grid_placement().origin, (14, 15));

    let (cw, ch) = renderer.cell_size();
    let width = 2 * inset + 4 * cw;
    let height = 2 * inset + 3 * ch + renderer.reserved_height();
    renderer.resize(width, height, 96)?;
    let mut frame = empty(4, 3);
    fill(&mut frame, 0, EXPLICIT);
    let footer = Rgb {
        r: 13,
        g: 158,
        b: 62,
    };
    let mut status = frame.cells[0].clone();
    status.bg = footer;
    renderer.status_cells().unwrap().push(status);
    let (x, y) = (inset, inset + renderer.content_top());
    let x_mid = x + 2 * cw;
    for (opacity, base_alpha, card_alpha) in
        [(0., 0, 41), (0.5, 128, 148), (1., 255, 255), (0., 0, 41)]
    {
        renderer.set_background_opacity(opacity);
        assert_eq!(renderer.grid_placement().origin, (x as i32, y as i32));
        let pixels = single_pixels(&mut renderer, &frame)?;
        let at = |x, y| pixel(&pixels, width, x, y);
        let base = at(0, 0);
        let center = at(x_mid, y + ch);
        // Hardware clear conversion can round the half-alpha tie either way.
        assert!(base[3].abs_diff(base_alpha) <= u8::from(opacity == 0.5));
        assert_eq!(center[3], card_alpha);
        if opacity < 1. {
            darker_translucent_card(base, center);
            let partial = at(x - 4, y - 3)[3];
            assert!(
                partial > base[3] && partial < center[3],
                "antialiased corner"
            );
        } else {
            assert_eq!(base, bgra(frame.default_bg));
            assert!(center[0] < base[0] && center[1] < base[1] && center[2] < base[2]);
        }
        for (outside_x, outside_y) in [
            (x_mid, y - 7),
            (x - 7, y + ch),
            (x + 4 * cw + 6, y + ch),
            (x_mid, y + 3 * ch + 6),
        ] {
            assert_eq!(at(outside_x, outside_y), base, "outside the card padding");
        }
        assert_eq!(at(x - 6, y - 6), base, "rounded corner");
        let edge = at(x_mid, y - 6);
        let inner = at(x_mid, y - 5);
        let side = at(x - 6, y + ch);
        let bottom = at(x_mid, y + 3 * ch + 5);
        assert!(
            edge[1] > inner[1] && inner[1] > center[1],
            "narrow focus contour with a soft inner edge"
        );
        assert!(
            edge[1] > side[1] && edge[1] > bottom[1] && bottom[1] > center[1],
            "top edge has the strongest highlight"
        );
        assert_eq!(at(x_mid, y - 4), center, "contour ends in the padding");
        assert_eq!(edge[3], center[3], "glow preserves Acrylic transparency");
        assert_eq!(at(x, y), bgra(EXPLICIT), "first cell's corner");
        assert_eq!(at(x + cw - 1, y + ch - 1), bgra(EXPLICIT));
        assert_eq!(at(width - 1, height - 1), bgra(footer), "full-width footer");
    }

    renderer.set_pane_focus_glow(Rgb { r: 255, g: 0, b: 0 });
    let focused = single_pixels(&mut renderer, &frame)?;
    let red_edge = pixel(&focused, width, x_mid, y - 6);
    let face = pixel(&focused, width, x_mid, y + ch);
    assert!(red_edge[2] > face[2] && red_edge[1] <= face[1]);
    let texture = renderer.readback_texture();
    renderer.render_to(&frame, false, &texture.create_view(&Default::default()))?;
    renderer.last_texture = Some(texture);
    let unfocused = read_pixels(&renderer)?;
    assert_eq!(pixel(&unfocused, width, x_mid, y - 6), face);

    frame.default_bg = Rgb { r: 0, g: 0, b: 0 };
    renderer.reconfigure(96, 0., None, 12.)?;
    let pixels = single_pixels(&mut renderer, &frame)?;
    assert_eq!(pixel(&pixels, width, 0, 0), [0; 4]);
    assert_eq!(pixel(&pixels, width, x_mid, y + ch), [0, 0, 0, 41]);

    // A clamped grid can have cells larger than the drawable viewport.
    let visible = (cw / 2, ch / 2);
    let narrow = 2 * inset + visible.0;
    renderer.resize(
        narrow,
        2 * inset + visible.1 + renderer.reserved_height(),
        96,
    )?;
    let pixels = single_pixels(&mut renderer, &frame)?;
    let at = |x, y| pixel(&pixels, narrow, x, y);
    assert_eq!(at(x + visible.0 - 1, y + visible.1 - 1), bgra(EXPLICIT));
    assert_ne!(at(x + visible.0, y), bgra(EXPLICIT), "right inset");
    assert_ne!(at(x, y + visible.1), bgra(EXPLICIT), "bottom inset");
    Ok(())
}

fn layered_pixels(
    renderer: &mut Renderer,
    frame: &Frame,
    split: SplitLayers<'_>,
) -> Result<(Pixels, Pixels)> {
    let foreground = renderer.readback_texture();
    let background = renderer.readback_texture();
    renderer.render_with_cursors(
        frame,
        true,
        &foreground.create_view(&Default::default()),
        Some(&background.create_view(&Default::default())),
        FrameOverlays {
            split,
            ..FrameOverlays::default()
        },
    )?;
    renderer.last_texture = Some(foreground);
    let ink = read_pixels(renderer)?;
    renderer.last_texture = Some(background);
    Ok((ink, read_pixels(renderer)?))
}

#[test]
#[ignore = "requires a Windows composition device and DX12 readback"]
fn layered_cards_keep_gutters_clear_at_rest_and_during_split() -> Result<()> {
    let window = HiddenWindow::new(w!("split pane card readback"))?;
    let dpi = 144;
    // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
    let mut renderer = unsafe { Renderer::new(window.0.0 as isize, dpi, 0.5, None, 12.)? };
    renderer.set_pane_cards(true);
    let x = renderer.card_inset();
    let y = x;
    assert_eq!(x, 21);
    let (cw, ch) = renderer.cell_size();
    let width = 2 * x + 5 * cw;
    let height = 2 * y + 5 * ch;
    renderer.resize(width, height, dpi)?;
    let _overlay = renderer.add_terminal_webview()?;
    let left = [0, 0, 2, 2];
    let below = [0, 3, 2, 2];
    let right = [3, 0, 2, 5];
    let mut frame = empty(5, 5);
    renderer.set_pane_focus(Some(PaneFocus {
        active: left,
        dividers: vec![2, 7, 10, 11, 12, 17, 22],
        backgrounds: [left, below, right]
            .map(|rect| PaneBackground {
                rect,
                color: frame.default_bg,
            })
            .to_vec(),
    }));
    fill(&mut frame, 0, EXPLICIT);
    fill(&mut frame, 2, EXPLICIT);
    let (ink, background) = layered_pixels(&mut renderer, &frame, SplitLayers::default())?;
    let base = pixel(&background, width, 0, 0);
    let gutter = x + 2 * cw + cw / 2;
    let middle = y + ch;
    let padding = super::CardStyle::pixels(6, dpi);
    let top = y - padding;
    let active_at = |row| pixel(&background, width, x + cw, row);
    let inactive_at = |row| pixel(&background, width, x + 4 * cw, row);
    assert!(
        active_at(top)[1] > active_at(middle)[1],
        "scaled focus contour"
    );
    assert_eq!(
        inactive_at(top),
        inactive_at(middle),
        "only the active pane is outlined"
    );
    let gap = 9; // 6 DIP at 150%.
    let vertical_gutter = (x + 2 * cw..x + 3 * cw)
        .filter(|&col| pixel(&background, width, col, middle) == base)
        .count();
    let horizontal_gutter = (y + 2 * ch..y + 3 * ch)
        .filter(|&row| pixel(&background, width, x + cw, row) == base)
        .count();
    assert_eq!(vertical_gutter, gap.min(cw as usize));
    assert_eq!(horizontal_gutter, gap.min(ch as usize));
    darker_translucent_card(base, pixel(&background, width, x + cw, middle));
    darker_translucent_card(base, pixel(&background, width, x + 4 * cw, middle));
    assert_eq!(pixel(&background, width, gutter, middle), base);
    assert_eq!(pixel(&ink, width, gutter, y), [0; 4]);
    assert_eq!(
        pixel(&ink, width, x + 2 * cw, y),
        [0; 4],
        "clear card padding"
    );
    assert_eq!(pixel(&ink, width, x, y), bgra(EXPLICIT));
    assert_eq!(
        pixel(&ink, width, x + cw, middle),
        [0; 4],
        "transparent over WebView"
    );

    let left_height = 2 * ch + ch / 3;
    let opening_top = y + left_height + 2;
    let left_clip = [x, y, 2 * cw, left_height];
    let opening_clip = [x + 6, opening_top, 2 * cw - 12, y + 5 * ch - opening_top];
    let right_clip = [x + 3 * cw, y, 2 * cw, 5 * ch];
    let mut snapshot = empty(2, 3);
    fill(&mut snapshot, 0, EXPLICIT);
    let color = frame.default_bg;
    let split = SplitLayers {
        panes: &[PositionedPane {
            origin: (x as i32, y as i32),
            clip: left_clip,
            active: true,
            frame: snapshot,
        }],
        backgrounds: &[
            PositionedBackground {
                clip: left_clip,
                color,
                active: true,
            },
            PositionedBackground {
                clip: opening_clip,
                color,
                active: false,
            },
            PositionedBackground {
                clip: right_clip,
                color,
                active: false,
            },
        ],
        dividers: &[],
        fading: None,
    };
    let (ink, moving) = layered_pixels(&mut renderer, &empty(5, 5), split)?;
    assert_eq!(
        pixel(&ink, width, x, y),
        bgra(EXPLICIT),
        "snapshot first cell"
    );
    assert_eq!(pixel(&ink, width, x + cw, opening_top - 1), [0; 4]);
    assert_eq!(pixel(&moving, width, x + cw, opening_top - 1), base);
    darker_translucent_card(base, pixel(&moving, width, x + cw, opening_top + 1));
    let opening_left = opening_clip[0] - padding;
    let opening_middle = opening_top + ch / 2;
    assert_eq!(
        pixel(&moving, width, opening_left - 1, opening_middle),
        base,
        "outside the opening card"
    );
    darker_translucent_card(base, pixel(&moving, width, opening_left, opening_middle));
    for row in 0..height {
        let start = (row * width + gutter) as usize;
        let end = ((row + 1) * width) as usize;
        assert_eq!(
            &moving[start..end],
            &background[start..end],
            "stationary sibling"
        );
    }
    Ok(())
}
