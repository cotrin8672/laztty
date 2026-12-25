use super::*;
use unicode_width::UnicodeWidthStr;

const CELL: (u32, u32) = (9, 19);
const SIDEBAR_WIDTH: u32 = 14 + 180;
const BUTTONS_X: i32 = 800 - 8 - 3 * 45;
const FOREGROUND: Rgb = Rgb {
    r: 230,
    g: 232,
    b: 235,
};

fn sidebar_layout() -> SidebarLayout {
    SidebarLayout {
        x: 14,
        y: 15,
        metrics: layout::SidebarMetrics {
            width: 180,
            pill_height: 28,
            gap: 4,
            pad_x: 12,
            icon_width: 14,
            icon_height: 11,
            icon_gap: 8,
            rows: 4,
            title_cols: 14,
            dpi: 96,
        },
    }
}

/// A 96-DPI window with a 26 px title bar, an 8 px card top gutter, and three
/// 45 px buttons at the right.
fn layout(offset: u32) -> Layout {
    Layout {
        client: (800, 600),
        cell: CELL,
        band: 26,
        hotzone: 16,
        hold: 34,
        offset,
        aperture_top: if offset > 0 { offset + 8 } else { 0 },
        bar_x: SIDEBAR_WIDTH,
        sidebar: Some(sidebar_layout()),
        bottom: 567,
        buttons_x: BUTTONS_X,
        button_width: 45,
    }
}

fn chrome(offset: u32) -> WindowChrome {
    WindowChrome {
        layout: Some(layout(offset)),
        tab_rows: vec![3, 4, 5],
        title_bar: true,
        animate: true,
        ..WindowChrome::default()
    }
}

fn at(x: i32, y: i32) -> POINT {
    POINT { x, y }
}

/// Paint the way the windows do: the offset follows the reveal.
fn present(chrome: &mut WindowChrome, now: Instant) -> u32 {
    let offset = chrome.target_offset(now).unwrap();
    chrome.layout = Some(layout(offset));
    chrome.last_paint = Some(now);
    offset
}

fn tab(index: usize, active: bool, directory: &str) -> TabLabel {
    TabLabel {
        index,
        active,
        directory: directory.into(),
        program: "C:/Program Files/nu/nu.exe".into(),
        program_status: None,
        progress: None,
        ssh_host: None,
        id: None,
        title: None,
    }
}

fn row_text(cells: &[Cell]) -> String {
    cells.iter().map(|cell| cell.text.as_str()).collect()
}

#[test]
fn top_edge_reveals_and_moves_back_from_its_current_position() {
    let start = Instant::now();
    let frame = Duration::from_millis(8);
    let mut chrome = chrome(0);
    assert!(
        !chrome.pointer_moved(Some(at(400, 16)), start),
        "below the hot zone"
    );
    assert!(chrome.pointer_moved(Some(at(400, 15)), start));
    assert_eq!(present(&mut chrome, start), 0);
    // The next frame follows the last paint, not the time of the query.
    let late = start + Duration::from_millis(5);
    assert_eq!(chrome.deadline(late, frame), Some(start + frame));
    let half = start + REVEAL_DURATION / 2;
    assert_eq!(present(&mut chrome, half), 13, "eased midpoint");
    let open = start + REVEAL_DURATION;
    assert_eq!(present(&mut chrome, open), 26);
    assert!(
        !chrome.tick(open, || None),
        "settled once the final offset is shown"
    );
    assert_eq!(chrome.deadline(open, frame), None, "idle while open");

    // Leave, wait out the dismissal, and reverse midway.
    assert!(!chrome.pointer_moved(Some(at(400, 300)), open));
    let dismiss = open + DISMISS_DELAY;
    assert_eq!(chrome.deadline(open, frame), Some(dismiss));
    assert!(chrome.tick(dismiss, || Some(at(400, 300))));
    let closing = dismiss + REVEAL_DURATION / 4;
    let partial = present(&mut chrome, closing);
    assert!((1..26).contains(&partial), "{partial}");
    assert!(chrome.pointer_moved(Some(at(400, 2)), closing));
    assert_eq!(
        present(&mut chrome, closing),
        partial,
        "reversal starts in place"
    );
    assert_eq!(present(&mut chrome, closing + REVEAL_DURATION), 26);
}

#[test]
fn an_unpainted_animation_stops_asking_for_frames() {
    let start = Instant::now();
    let mut chrome = chrome(0);
    chrome.pointer_moved(Some(at(0, 0)), start);
    present(&mut chrome, start);
    let after = start + REVEAL_DURATION + SETTLE_LIMIT;
    assert_eq!(chrome.deadline(after, Duration::from_millis(8)), None);
}

#[test]
fn open_bar_holds_over_its_area_and_the_buttons_without_flicker() {
    let now = Instant::now();
    let mut chrome = chrome(0);
    chrome.pointer_moved(Some(at(10, 0)), now);
    let open = now + REVEAL_DURATION;
    present(&mut chrome, open);
    // Hysteresis: the hold zone extends past the 16 px hot zone and the band.
    for y in [16, 26, 33] {
        chrome.pointer_moved(Some(at(400, y)), open);
        assert_eq!(chrome.reveal.dismiss_at, None, "y={y}");
    }
    chrome.pointer_moved(Some(at(780, 10)), open);
    assert_eq!(chrome.hover, Some(WindowButton::Close));
    // Leaving the client for the caption arms the dismissal; the caption's
    // non-client moves cancel it.
    chrome.pointer_moved(None, open);
    assert_eq!(chrome.reveal.dismiss_at, Some(open + DISMISS_DELAY));
    chrome.pointer_moved(Some(at(300, 5)), open + Duration::from_millis(10));
    assert_eq!(chrome.reveal.dismiss_at, None);
    // A due dismissal with the cursor still on the bar keeps it open and idle.
    chrome.pointer_moved(None, open);
    let due = open + DISMISS_DELAY;
    assert!(!chrome.tick(due, || Some(at(300, 5))));
    assert!(chrome.reveal.open());
    assert_eq!(chrome.deadline(due, Duration::from_millis(8)), None);
    // A held button keeps it open; leaving for good closes it.
    chrome.press(WindowButton::Close);
    chrome.pointer_moved(None, due);
    let later = due + DISMISS_DELAY;
    chrome.tick(later, || None);
    assert!(chrome.reveal.open());
    assert_eq!(
        chrome.release(Some(at(400, 400)), later),
        Some(None),
        "released elsewhere"
    );
    assert_eq!(
        chrome.release(Some(at(780, 10)), later),
        None,
        "no second activation"
    );
    chrome.pointer_moved(None, later);
    assert!(chrome.tick(later + DISMISS_DELAY, || None));
    assert!(!chrome.reveal.open());
    assert_eq!(chrome.hover, None);
    chrome.press(WindowButton::Minimize);
    chrome.cancel_press(later);
    assert!(!chrome.pressing());
}

/// A press held past the dismissal and released in the terminal with no
/// further move must still close the bar: the release re-arms the dismissal.
#[test]
fn release_or_cancel_after_a_held_dismissal_closes_without_another_move() {
    let frame = Duration::from_millis(8);
    let cases = [
        ("terminal", Some(at(400, 300))),
        ("unknown", None),
        ("cancel", None),
    ];
    for (name, release_point) in cases {
        let start = Instant::now();
        let mut chrome = chrome(0);
        chrome.pointer_moved(Some(at(400, 0)), start);
        let open = start + REVEAL_DURATION;
        present(&mut chrome, open);
        let maximize = at(BUTTONS_X + 45, 10);
        chrome.pointer_moved(Some(maximize), open);
        chrome.press(WindowButton::Maximize);
        // Moving into the terminal while held arms the dismissal; the due tick
        // keeps the bar open for the held button and clears the deadline.
        chrome.pointer_moved(Some(at(400, 300)), open);
        let held = open + DISMISS_DELAY + Duration::from_millis(50);
        assert!(!chrome.tick(held, || Some(at(400, 300))), "{name}");
        assert!(chrome.reveal.open(), "{name}");
        assert_eq!(chrome.deadline(held, frame), None, "{name}");

        let up = held + Duration::from_millis(10);
        if name == "cancel" {
            chrome.cancel_press(up);
        } else {
            assert_eq!(chrome.release(release_point, up), Some(None), "{name}");
        }
        assert!(!chrome.pressing(), "{name}");
        assert_eq!(chrome.hover, None, "{name}");
        let dismiss = up + DISMISS_DELAY;
        assert_eq!(chrome.deadline(up, frame), Some(dismiss), "{name}");
        assert!(chrome.tick(dismiss, || Some(at(400, 300))), "{name}");
        assert!(!chrome.reveal.open(), "{name}");
    }

    // Released back over the pressed button: activates, and the bar stays.
    let now = Instant::now();
    let mut chrome = chrome(0);
    chrome.pointer_moved(Some(at(400, 0)), now);
    let open = now + REVEAL_DURATION;
    present(&mut chrome, open);
    let maximize = at(BUTTONS_X + 45, 10);
    chrome.press(WindowButton::Maximize);
    assert_eq!(
        chrome.release(Some(maximize), open),
        Some(Some(WindowButton::Maximize))
    );
    assert_eq!(chrome.hover, Some(WindowButton::Maximize));
    assert_eq!(chrome.reveal.dismiss_at, None);
}

#[test]
fn disabled_title_bar_and_missing_animation_settle_immediately() {
    let now = Instant::now();
    let mut chrome = chrome(0);
    chrome.animate = false;
    chrome.pointer_moved(Some(at(0, 0)), now);
    assert_eq!(present(&mut chrome, now), 26);
    chrome.title_bar = false;
    assert!(!chrome.pointer_moved(Some(at(0, 0)), now));
    chrome.reset();
    assert_eq!(present(&mut chrome, now), 0);
}

#[test]
fn buttons_caption_and_sidebar_rows_follow_the_painted_offset() {
    let hidden = chrome(0);
    assert_eq!(hidden.hit(at(790, 5)), None, "no buttons while hidden");
    assert!(!hidden.caption_contains(at(400, 5)));
    assert!(!hidden.covers(at(400, 5)));

    let open = chrome(26);
    let x = BUTTONS_X;
    assert_eq!(
        open.hit(at(x, 0)),
        Some(ChromeHit::Button(WindowButton::Minimize))
    );
    assert_eq!(
        open.hit(at(x + 45, 25)),
        Some(ChromeHit::Button(WindowButton::Maximize))
    );
    assert_eq!(
        open.hit(at(x + 134, 12)),
        Some(ChromeHit::Button(WindowButton::Close))
    );
    assert_eq!(open.hit(at(x + 135, 12)), None, "right margin");
    assert_eq!(open.hit(at(x, 26)), None, "below the band");
    assert!(open.covers(at(SIDEBAR_WIDTH as i32, 25)));
    assert!(open.covers(at(400, 25)));
    assert!(
        open.covers(at(400, 33)),
        "top gutter above the moved card aperture shields hidden content"
    );
    assert!(!open.covers(at(400, 34)));
    assert!(
        !open.covers(at(SIDEBAR_WIDTH as i32 - 1, 25)),
        "sidebar shares the foreground plane"
    );
    assert!(open.caption_contains(at(SIDEBAR_WIDTH as i32, 12)));
    assert!(open.caption_contains(at(x - 1, 12)));
    assert!(!open.caption_contains(at(SIDEBAR_WIDTH as i32 - 1, 12)));
    assert!(!open.caption_contains(at(x, 12)), "buttons are client area");
    assert!(!open.caption_contains(at(400, 26)));
    // Without a sidebar, the overlay and caption span from x = 0.
    let mut no_sidebar = chrome(26);
    no_sidebar.layout = Some(Layout {
        bar_x: 0,
        sidebar: None,
        ..layout(26)
    });
    assert!(no_sidebar.covers(at(0, 12)));
    assert!(no_sidebar.caption_contains(at(0, 12)));
    // While sliding in, the band drags and covers underlying targets, but its
    // buttons cannot be activated yet.
    let sliding = chrome(25);
    assert_eq!(sliding.hit(at(x, 6)), None);
    assert!(sliding.caption_contains(at(x, 6)));
    assert!(!sliding.caption_contains(at(x, 25)));
    assert!(sliding.covers(at(x, 6)));
    assert!(sliding.covers(at(x, 32)));
    assert!(!sliding.covers(at(x, 33)));

    // Sidebar pills stay at fixed coordinates and remain fully visible and
    // clickable above the bar's y threshold while the card region is covered.
    let top = 15;
    let stride = 28 + 4;
    assert_eq!(hidden.hit(at(14, top)), Some(ChromeHit::Tab(3)));
    assert_eq!(
        open.hit(at(14, top)),
        Some(ChromeHit::Tab(3)),
        "sidebar tab stays clickable while title bar is open"
    );
    assert_eq!(
        open.hit(at(14, 25)),
        Some(ChromeHit::Tab(3)),
        "sidebar tab stays clickable above the bar's y threshold"
    );
    assert!(!open.covers(at(14, 20)));
    assert!(!open.caption_contains(at(14, 20)));
    assert_eq!(open.hit(at(14, 26)), Some(ChromeHit::Tab(3)));
    assert_eq!(
        open.hit(at(14 + 180 - 1, top + 27)),
        Some(ChromeHit::Tab(3))
    );
    let partial = chrome(20);
    assert_eq!(
        partial.hit(at(14, 19)),
        Some(ChromeHit::Tab(3)),
        "sidebar tab stays clickable mid-reveal"
    );
    assert_eq!(partial.hit(at(14, 20)), Some(ChromeHit::Tab(3)));
    assert_eq!(open.hit(at(14, top + 28)), None, "gap between pills");
    assert_eq!(open.hit(at(14, top + 31)), None, "gap between pills");
    assert_eq!(open.hit(at(14, top + stride)), Some(ChromeHit::Tab(4)));
    assert_eq!(
        open.hit(at(14 + 180 - 1, top + 2 * stride + 27)),
        Some(ChromeHit::Tab(5))
    );
    assert_eq!(open.hit(at(14 + 180, top + stride)), None);
    assert_eq!(hidden.hit(at(14, top - 1)), None);
    assert_eq!(
        open.hit(at(14, top + 3 * stride)),
        None,
        "row without a tab"
    );
    assert!(matches!(
        open.hit(at(14, top + stride)),
        Some(ChromeHit::Tab(4))
    ));
    // Rows past the cards' bottom are clipped for input too.
    let mut low = chrome(26);
    low.layout = Some(Layout {
        bottom: u32::try_from(top + stride + 5).unwrap(),
        ..layout(26)
    });
    assert_eq!(low.hit(at(14, top + stride + 4)), Some(ChromeHit::Tab(4)));
    assert_eq!(low.hit(at(14, top + stride + 5)), None);

    // Sidebar row hover tracks the same stationary pill geometry even above
    // the open title bar's bottom edge.
    let now = Instant::now();
    let mut hovered = chrome(26);
    hovered.title_bar = false;
    assert!(hovered.pointer_moved(Some(at(20, 20)), now));
    assert_eq!(hovered.hovered_tab, Some(3));
    assert!(!hovered.pointer_moved(Some(at(20, 26)), now));
    assert_eq!(hovered.hovered_tab, Some(3));
    assert!(hovered.pointer_moved(Some(at(20, top + stride + 10)), now));
    assert_eq!(hovered.hovered_tab, Some(4));
    assert!(!hovered.pointer_moved(Some(at(40, top + stride + 12)), now));
    assert!(
        hovered.pointer_moved(Some(at(20, top + 29)), now),
        "leaving into gap clears hover"
    );
    assert_eq!(hovered.hovered_tab, None);

    // Title bar overlay band covers only the terminal/card width under the buttons.
    let bar_width = open.layout.unwrap().bar_width();
    assert_eq!(bar_width, 800 - SIDEBAR_WIDTH);
    assert_eq!(
        title_bar_shapes(bar_width, 26),
        vec![ChromeShape::Backdrop {
            rect: [0., 0., bar_width as f32, 26.],
        }]
    );
    assert!(title_bar_shapes(0, 26).is_empty());
    assert!(title_bar_shapes(bar_width, 0).is_empty());
}

#[test]
fn sidebar_keeps_the_active_tab_in_view_and_shortens_long_titles() {
    let options = StatusLineOptions::default();
    let long = "a-very-long-directory-name";
    let tabs: Vec<_> = (0..10)
        .map(|index| tab(index, index == 8, &format!("C:/work/{long}-{index}")))
        .collect();
    let cols = 14u16;
    let (cells, rows) = sidebar_cells(&tabs, cols, 4, options, FOREGROUND, Some(6));
    assert_eq!(rows, [5, 6, 7, 8]);
    assert_eq!(cells.len(), usize::from(cols) * 4);
    let text =
        |row: usize| row_text(&cells[row * usize::from(cols)..(row + 1) * usize::from(cols)]);
    assert!(
        !text(3).contains(">_"),
        "icon is a vector shape, not text: {}",
        text(3)
    );
    assert!(text(3).starts_with("nu · a-"), "{}", text(3));
    assert_eq!(text(3), "nu · a-very… 9");
    assert!(
        UnicodeWidthStr::width(text(3).as_str()) <= usize::from(cols),
        "retained suffix must fit within {cols} columns: {}",
        text(3)
    );
    // Every sidebar cell is regular text on a transparent background; pills are drawn as shapes.
    assert!(
        cells
            .iter()
            .all(|cell| cell.default_background && !cell.bold)
    );
    let active = &cells[3 * usize::from(cols)..];
    assert!(active.iter().all(|cell| cell.fg == FOREGROUND));
    let hovered_fg = cells[usize::from(cols)].fg;
    let idle_fg = cells[0].fg;
    assert_ne!(idle_fg, FOREGROUND);
    assert_ne!(hovered_fg, idle_fg);

    // A unique long title without collisions ends at the ellipsis within the width limit.
    let single = [tab(0, true, &format!("C:/work/{long}"))];
    let (single_cells, single_rows) = sidebar_cells(&single, cols, 4, options, FOREGROUND, None);
    assert_eq!(single_rows, [0]);
    let single_text = row_text(&single_cells);
    assert!(single_text.ends_with('…'), "{single_text}");
    assert!(UnicodeWidthStr::width(single_text.as_str()) <= usize::from(cols));

    let (_, rows) = sidebar_cells(&tabs[..2], cols, 4, options, FOREGROUND, None);
    assert_eq!(rows, [0, 1], "short lists start at the top");
    let first = [tab(0, true, "C:/x")];
    assert_eq!(
        sidebar_cells(&first, cols, 0, options, FOREGROUND, None).1,
        Vec::<usize>::new()
    );
    assert_eq!(
        sidebar_cells(&first, 0, 4, options, FOREGROUND, None).1,
        Vec::<usize>::new()
    );
}

#[test]
fn sidebar_shapes_draw_selected_and_hover_pills_with_outline_icons() {
    let mut tabs = [
        tab(0, true, "C:/work/a"),
        tab(1, false, "C:/work/b"),
        tab(2, false, "C:/work/c"),
    ];
    tabs[0].program_status = Some("Done".into());
    let sidebar = sidebar_layout();
    let shapes = sidebar_shapes(&tabs, sidebar.metrics, FOREGROUND, Some(1));
    let pills: Vec<_> = shapes
        .iter()
        .filter_map(|shape| match *shape {
            ChromeShape::Box {
                rect,
                radius,
                stroke: 0.,
                color,
                alpha,
            } if color == FOREGROUND => Some((rect, radius, color, alpha)),
            _ => None,
        })
        .collect();
    assert_eq!(pills.len(), 2, "only selected and hovered rows get pills");
    assert_eq!(
        pills[0],
        (
            [0., 0., 180., 28.],
            PILL_RADIUS_DIP,
            FOREGROUND,
            SELECTED_PILL_ALPHA
        )
    );
    assert_eq!(
        pills[1],
        (
            [0., 32., 180., 28.],
            PILL_RADIUS_DIP,
            FOREGROUND,
            HOVER_PILL_ALPHA
        )
    );
    assert!(pills[1].3 < pills[0].3);
    let dots = shapes
        .iter()
        .filter(|shape| matches!(shape, ChromeShape::Box { color, stroke: 0., .. } if *color == STATUS_OK))
        .count();
    assert_eq!(
        dots, 1,
        "tab with program_status gets a right-aligned status dot"
    );
    let stroked_boxes = shapes
        .iter()
        .filter(|shape| matches!(shape, ChromeShape::Box { stroke, .. } if *stroke > 0.))
        .count();
    let icon_lines = shapes
        .iter()
        .filter(|shape| matches!(shape, ChromeShape::Line { .. }))
        .count();
    assert_eq!(
        stroked_boxes, 5,
        "two pill borders plus three outline terminal frames"
    );
    assert_eq!(icon_lines, 9, "three prompt strokes per icon");
}

#[test]
fn tabs_sharing_a_directory_get_distinct_titles() {
    let options = StatusLineOptions::default();
    let mut tabs = vec![tab(0, true, "C:/work/app"), tab(1, false, "C:/work/app")];
    assert_eq!(
        sidebar_titles(&tabs, options, usize::MAX),
        ["nu · app 1", "nu · app 2"]
    );
    tabs[1].program = "nvim".into();
    assert_eq!(
        sidebar_titles(&tabs, options, usize::MAX),
        ["nu · app", "nvim · app"]
    );
    tabs[1].ssh_host = Some("lab".into());
    tabs[1].program_status = Some("Busy".into());
    assert_eq!(sidebar_titles(&tabs, options, usize::MAX)[1], "lab · Busy");

    // The tab number survives truncation at typical and narrow title widths:
    // the base title shrinks to make room for it.
    let rendered = |tabs: &[TabLabel], cols: u16| -> Vec<String> {
        let (cells, _) = sidebar_cells(tabs, cols, 4, options, FOREGROUND, None);
        let cols = usize::from(cols);
        cells
            .chunks(cols)
            .map(|row| row_text(row).trim_end().to_owned())
            .collect()
    };
    let mut python = vec![
        tab(0, true, "C:/tools/python.exe-dist"),
        tab(1, false, "C:/tools/python.exe-dist"),
    ];
    for tab in &mut python {
        tab.program = "C:/Python/python.exe".into();
    }
    for cols in [18u16, 10] {
        let rows = rendered(&python, cols);
        assert_ne!(rows[0], rows[1], "cols {cols}: {rows:?}");
        assert!(
            rows[0].ends_with(" 1") && rows[1].ends_with(" 2"),
            "cols {cols}: {rows:?}"
        );
        assert!(UnicodeWidthStr::width(rows[0].as_str()) <= usize::from(cols));
        assert!(UnicodeWidthStr::width(rows[1].as_str()) <= usize::from(cols));
    }
    assert_eq!(rendered(&python, 18)[1], "python · python… 2");
    assert_eq!(rendered(&python, 10)[1], "python … 2");

    // Distinct titles that only collide once truncated are numbered too, and
    // left alone where they fit.
    let projects = [
        tab(0, true, "C:/work/project-alpha"),
        tab(1, false, "C:/work/project-beta"),
    ];
    assert_eq!(
        rendered(&projects, 18),
        ["nu · project-a…", "nu · project-b…"]
    );
    assert_eq!(rendered(&projects, 10), ["nu · pr… 1", "nu · pr… 2"]);
}

#[test]
fn buttons_follow_the_windows_11_caption() {
    let key = ButtonsKey {
        hover: None,
        maximized: false,
        foreground: FOREGROUND,
        width: 46,
        band: 32,
        dpi: 96,
    };
    let paint = |shapes: &[ChromeShape]| -> Vec<(Rgb, f32)> {
        shapes
            .iter()
            .map(|shape| match *shape {
                ChromeShape::Box { color, alpha, .. } | ChromeShape::Line { color, alpha, .. } => {
                    (color, alpha)
                }
                ChromeShape::Backdrop { .. } => unreachable!("buttons draw no backdrop"),
            })
            .collect()
    };
    // Idle: no fills, one stroke each for minimize and maximize and two for
    // close, all in the opaque theme foreground rather than an accent colour.
    let idle = button_shapes(key);
    assert_eq!(idle.len(), 4);
    assert!(paint(&idle).iter().all(|&paint| paint == (FOREGROUND, 1.)));
    let ChromeShape::Box { rect, .. } = idle[1] else {
        panic!("maximize is an outlined box");
    };
    assert_eq!(
        rect,
        [64., 11., 10., 10.],
        "centred in its slot and the band"
    );

    let close = button_shapes(ButtonsKey {
        hover: Some(WindowButton::Close),
        ..key
    });
    let ChromeShape::Box {
        rect, color, alpha, ..
    } = close[2]
    else {
        panic!("close hover fills its slot under the icon");
    };
    assert_eq!((color, alpha), (CLOSE_HOVER, 1.));
    assert_eq!(rect, [92., 0., 46., 32.], "the whole slot, square");
    assert!(
        paint(&close[3..])
            .iter()
            .all(|&paint| paint == (CLOSE_HOVER_ICON, 1.))
    );

    // Minimize, the neutral hover fill, the restore window and the corner of
    // the one behind it, then close.
    let restore = button_shapes(ButtonsKey {
        hover: Some(WindowButton::Maximize),
        maximized: true,
        ..key
    });
    assert_eq!(restore.len(), 7);
    assert_eq!(paint(&restore)[1], (FOREGROUND, BUTTON_HOVER_ALPHA));
}
