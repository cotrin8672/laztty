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
        buttons_x: BUTTONS_X,
        button_width: 45,
    }
}

fn chrome(offset: u32) -> WindowChrome {
    WindowChrome {
        layout: Some(layout(offset)),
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
    for y in [16, 26, 33] {
        chrome.pointer_moved(Some(at(400, y)), open);
        assert_eq!(chrome.reveal.dismiss_at, None, "y={y}");
    }
    chrome.pointer_moved(Some(at(780, 10)), open);
    assert_eq!(chrome.hover, Some(WindowButton::Close));
    chrome.pointer_moved(None, open);
    assert_eq!(chrome.reveal.dismiss_at, Some(open + DISMISS_DELAY));
    chrome.pointer_moved(Some(at(300, 5)), open + Duration::from_millis(10));
    assert_eq!(chrome.reveal.dismiss_at, None);
    chrome.pointer_moved(None, open);
    let due = open + DISMISS_DELAY;
    assert!(!chrome.tick(due, || Some(at(300, 5))));
    assert!(chrome.reveal.open());
    assert_eq!(chrome.deadline(due, Duration::from_millis(8)), None);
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
fn buttons_and_caption_follow_the_painted_offset() {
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
    let mut no_sidebar = chrome(26);
    no_sidebar.layout = Some(Layout {
        bar_x: 0,
        ..layout(26)
    });
    assert!(no_sidebar.covers(at(0, 12)));
    assert!(no_sidebar.caption_contains(at(0, 12)));
    let sliding = chrome(25);
    assert_eq!(sliding.hit(at(x, 6)), None);
    assert!(sliding.caption_contains(at(x, 6)));
    assert!(!sliding.caption_contains(at(x, 25)));
    assert!(sliding.covers(at(x, 6)));
    assert!(sliding.covers(at(x, 32)));
    assert!(!sliding.covers(at(x, 33)));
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
    let idle = button_shapes(key);
    assert_eq!(idle.len(), 4);
    assert!(paint(&idle).iter().all(|&paint| paint == (FOREGROUND, 1.)));
    let ChromeShape::Box { rect, .. } = idle[1] else {
        panic!("maximize is an outlined box");
    };
    assert_eq!(rect, [64., 11., 10., 10.]);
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
    assert_eq!(rect, [92., 0., 46., 32.]);
    assert!(
        paint(&close[3..])
            .iter()
            .all(|&paint| paint == (CLOSE_HOVER_ICON, 1.))
    );
    let restore = button_shapes(ButtonsKey {
        hover: Some(WindowButton::Maximize),
        maximized: true,
        ..key
    });
    assert_eq!(restore.len(), 7);
    assert_eq!(paint(&restore)[1], (FOREGROUND, BUTTON_HOVER_ALPHA));
}

#[allow(dead_code)]
fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}
