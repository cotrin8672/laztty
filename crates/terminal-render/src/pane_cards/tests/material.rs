use super::{
    HiddenWindow, PaneBackground, PaneFocus, Renderer, Result, Rgb, SplitLayers, bgra, empty,
    layered_pixels, pixel, single_pixels, w,
};

fn over(front: [u8; 4], behind: [u8; 4]) -> [u8; 4] {
    let transmission = 255 - u16::from(front[3]);
    std::array::from_fn(|i| {
        let visible = u16::from(front[i]) + (u16::from(behind[i]) * transmission + 127) / 255;
        u8::try_from(visible).unwrap()
    })
}

fn backplates(x: u32, y: u32) -> [[u8; 4]; 2] {
    let checker = ((x / 12 + y / 9) % 2) as usize;
    let stripe = (y / 7 % 2) as usize;
    [
        [[162, 80, 198, 255], [212, 142, 74, 255]][checker],
        [[69, 201, 89, 255], [108, 233, 161, 255]][stripe],
    ]
}

#[test]
#[ignore = "requires a Windows composition device and DX12 readback"]
fn acrylic_layers_transmit_patterned_backplates_below_chrome() -> Result<()> {
    let window = HiddenWindow::new(w!("Acrylic material readback"))?;
    // SAFETY: `window` is a live `HiddenWindow` that outlives `renderer`.
    let mut renderer = unsafe { Renderer::new(window.0.0 as isize, 96, 0.0, None, 12.0)? };
    renderer.set_pane_cards(true);
    let inset = renderer.card_inset();
    let (cw, ch) = renderer.cell_size();
    let width = 2 * inset + 5 * cw;
    let height = 2 * inset + 4 * ch;
    renderer.resize(width, height, 96)?;

    let mut frame = empty(5, 3);
    frame.default_bg = Rgb {
        r: 32,
        g: 41,
        b: 48,
    };
    let left = [0, 0, 2, 3];
    let right = [3, 0, 2, 3];
    renderer.set_pane_focus(Some(PaneFocus {
        active: left,
        dividers: vec![2, 7, 12],
        backgrounds: [left, right]
            .map(|rect| PaneBackground {
                rect,
                color: frame.default_bg,
            })
            .to_vec(),
    }));
    let mut chrome = frame.cells[0].clone();
    chrome.default_background = false;
    chrome.bg = Rgb {
        r: 61,
        g: 98,
        b: 74,
    };
    let chrome_color = bgra(chrome.bg);
    crate::test_support::place_chrome_row(&mut renderer, chrome, width, height - ch);

    let flat = single_pixels(&mut renderer, &frame)?;
    let _overlay = renderer.add_terminal_webview()?;
    let (foreground, background) = layered_pixels(&mut renderer, &frame, SplitLayers::default())?;
    let x = inset;
    let y = inset;
    let mid = y + ch;
    let chrome_top = height - ch;
    for (name, (sample_x, sample_y)) in [
        ("outer top", (x + cw, 0)),
        ("outer side", (x - 7, mid)),
        ("outer corner", (x - 6, y - 6)),
        ("split gutter", (x + 2 * cw + cw / 2, mid)),
        ("above chrome", (x + cw, chrome_top - 1)),
        ("antialiased corner", (x - 4, y - 3)),
        ("card center", (x + cw, mid)),
        ("chrome over margin", (0, chrome_top)),
        ("chrome over card", (x + cw, chrome_top)),
    ] {
        let single = pixel(&flat, width, sample_x, sample_y);
        let ink = pixel(&foreground, width, sample_x, sample_y);
        let workspace = pixel(&background, width, sample_x, sample_y);
        let [a, b] = backplates(sample_x, sample_y);
        let layered = over(ink, workspace);
        assert_eq!(single, layered, "single and layered {name}");
        assert!(single[..3].iter().all(|&channel| channel <= single[3]));
        let [sample_a, sample_b] = [over(single, a), over(single, b)];
        match name {
            "chrome over margin" | "chrome over card" => {
                if name == "chrome over margin" {
                    assert_eq!(workspace, [0; 4]);
                } else {
                    assert!(workspace[3].abs_diff(36) <= 1);
                }
                assert_eq!(ink, chrome_color);
                assert_eq!([sample_a, sample_b], [chrome_color; 2]);
            }
            "card center" | "above chrome" => {
                assert_eq!(ink, [0; 4]);
                assert!(
                    workspace[3].abs_diff(36) <= 1,
                    "premultiplied tint alpha over DWM"
                );
                for channel in 0..3 {
                    assert!(sample_a[channel] <= a[channel] && sample_b[channel] <= b[channel]);
                    let reference = f32::from(a[channel].abs_diff(b[channel]));
                    let measured = f32::from(sample_a[channel].abs_diff(sample_b[channel]));
                    assert!((measured - 0.86 * reference).abs() < 2.0);
                }
            }
            "antialiased corner" => {
                assert_eq!(ink, [0; 4]);
                let outline_alpha = pixel(&background, width, x + cw, y - 6)[3];
                assert!((1..outline_alpha).contains(&workspace[3]));
                assert_ne!([sample_a, sample_b], [a, b]);
            }
            _ => {
                assert_eq!(ink, [0; 4], "transparent foreground over {name}");
                assert_eq!(workspace, [0; 4], "transparent workspace at {name}");
                assert_eq!([sample_a, sample_b], [a, b]);
            }
        }
    }
    Ok(())
}
