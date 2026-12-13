use super::*;
use crate::host::pointer_capture::AppButton;
use PointerInput::{Button, Move, Wheel};
use laztty_core::Modifiers;
use laztty_session::{Direction, PaneRect};
use windows_sys::Win32::Foundation::POINT;

const RELEASE: PointerInput = Button(Released, MouseButton::Left);
const SPLIT: SplitDrag = SplitDrag {
    pane: 7,
    direction: Direction::Right,
};

#[test]
fn captured_drag_consumes_other_buttons_and_finishes_only_on_left_release() {
    let mut pointer = PointerCapture::default();
    pointer.start_split_drag(SPLIT);
    let edge = || panic!("captured input must skip sidebar hit testing");
    assert_eq!(
        capture(Move, &pointer, edge),
        Capture::Split(SPLIT, Drag::Move)
    );
    assert_eq!(
        capture(Button(Released, MouseButton::Right), &pointer, edge),
        Capture::Split(SPLIT, Drag::Ignore)
    );
    assert_eq!(
        capture(RELEASE, &pointer, edge),
        Capture::Split(SPLIT, Drag::Finish)
    );
    pointer.finish_split_drag();
    assert_eq!(capture(RELEASE, &pointer, || Some(4)), Capture::Edge(4));
    pointer.start_sidebar_drag(4);
    assert_eq!(
        capture(Wheel(-1), &pointer, edge),
        Capture::Sidebar(4, Drag::Ignore)
    );
    assert_eq!(
        capture(RELEASE, &pointer, edge),
        Capture::Sidebar(4, Drag::Finish)
    );
    pointer.finish_sidebar_drag();
    assert_eq!(capture(Wheel(-1), &pointer, edge), Capture::Continue);
    assert_eq!(capture(RELEASE, &pointer, || None), Capture::ReleaseChrome);
}

#[test]
fn selection_crosses_sidebar_and_webview_until_release() {
    let mut pointer = PointerCapture::default();
    pointer.start_selection_drag(POINT { x: 32, y: 20 });
    for (input, expected) in [
        (Move, Capture::Continue),
        (Wheel(1), Capture::Continue),
        (RELEASE, Capture::ReleaseChrome),
    ] {
        assert_eq!(capture(input, &pointer, || Some(4)), expected);
        let target = layers(&pointer, || {
            panic!("selection must skip chrome hit testing")
        });
        assert_eq!(
            surface(input, target, || panic!()).unwrap(),
            Surface::Terminal
        );
    }
    pointer.finish_selection_drag();
    assert_eq!(capture(Move, &pointer, || Some(4)), Capture::Edge(4));
}

#[test]
fn application_button_keeps_its_release_after_local_selection_ends() {
    let mut pointer = PointerCapture::default();
    pointer.press_app_button(AppButton {
        pane: 7,
        button: MouseButton::Right,
        col: 3,
        row: 1,
        mods: Modifiers::default(),
        pixels: crate::host::pointer::mouse_pixels((32, 20), (10, 20)),
    });
    pointer.start_selection_drag(POINT { x: 32, y: 20 });
    pointer.finish_selection_drag();
    let release = Button(Released, MouseButton::Right);
    assert_eq!(capture(release, &pointer, || Some(4)), Capture::Continue);
    let target = layers(&pointer, || panic!("app holds the pointer over the tab"));
    assert_eq!(
        surface(release, target, || panic!()).unwrap(),
        Surface::Terminal
    );
    pointer.take_app_button();
    let tab = ChromeHit::Tab(3);
    let target = layers(&pointer, || Layers {
        hit: Some(tab),
        covered: true,
        webview_capture: false,
    });
    assert_eq!(
        surface(Move, target, || panic!()).unwrap(),
        Surface::Chrome(tab)
    );
}

#[test]
fn chrome_hit_wins_over_webview_capture_but_mask_allows_captured_release() {
    let tab = ChromeHit::Tab(3);
    let masked = |hit, webview_capture| {
        Some(Layers {
            hit,
            covered: true,
            webview_capture,
        })
    };
    assert_eq!(
        surface(RELEASE, masked(Some(tab), true), || panic!()).unwrap(),
        Surface::Chrome(tab)
    );
    assert_eq!(
        surface(RELEASE, masked(None, false), || panic!()).unwrap(),
        Surface::Covered
    );
    assert_eq!(
        surface(RELEASE, masked(None, true), || Ok(true)).unwrap(),
        Surface::WebView
    );
    assert_eq!(
        surface(RELEASE, masked(None, true), || Ok(false)).unwrap(),
        Surface::Covered
    );
}

#[test]
fn only_webview_miss_reaches_body_and_wheel_is_not_sent_twice() {
    let open = || {
        Some(Layers {
            hit: None,
            covered: false,
            webview_capture: false,
        })
    };
    let press = Button(Pressed, MouseButton::Left);
    assert_eq!(surface(press, open(), || Ok(false)).unwrap(), Surface::Body);
    assert_eq!(
        surface(press, open(), || Ok(true)).unwrap(),
        Surface::WebView
    );
    let error = surface(press, open(), || anyhow::bail!("paint failed")).unwrap_err();
    assert_eq!(error.to_string(), "paint failed");
    assert_eq!(
        surface(Wheel(2), open(), || panic!()).unwrap(),
        Surface::Body
    );
}

#[test]
fn divider_precedes_pane_and_inactive_wheel_keeps_column_ticks_and_focus() {
    let pane = PanePlacement {
        id: 9,
        rect: PaneRect {
            x: 12,
            y: 0,
            w: 10,
            h: 6,
        },
    };
    let cell = (4, -1);
    let hit = || Some((pane, cell));
    let route = |input| body(input, None, hit, || 7);
    assert_eq!(
        body(Move, Some(SPLIT), || panic!(), || panic!()),
        Body::Split(SPLIT)
    );
    assert_eq!(route(Move), Body::Hover(9, cell));
    assert_eq!(route(Wheel(-3)), Body::Wheel(pane, 4, -3));
    assert_eq!(route(RELEASE), Body::Terminal(None));
    assert_eq!(
        route(Button(Pressed, MouseButton::Right)),
        Body::Activate(9)
    );
    assert_eq!(body(Wheel(1), None, hit, || 9), Body::Terminal(Some(cell)));
    assert_eq!(body(Move, None, || None, || panic!()), Body::Outside);
}
