use super::*;
use laztty_geometry::{PixelRect, SurfacePlacement};

fn target(id: u64) -> Target {
    Target {
        id: (1, id),
        interactive: true,
        zindex: 0,
        placement: SurfacePlacement {
            bounds: PixelRect {
                left: 10,
                top: -20,
                right: 110,
                bottom: 40,
            },
            clip: PixelRect {
                left: 0,
                top: 20,
                right: 90,
                bottom: 60,
            },
        },
    }
}

#[test]
fn clipped_page_uses_full_origin_and_capture_survives_reordering() {
    let mut surfaces = Surfaces {
        targets: vec![target(1), target(2)],
        ..Default::default()
    };
    let hit = surfaces.hit(POINT { x: 60, y: 10 }).unwrap();
    assert_eq!(hit.0.id, (1, 2));
    assert_eq!((hit.1.x, hit.1.y), (50, 30));
    let clipped = POINT { x: 105, y: 20 };
    assert!(surfaces.hit(clipped).is_none());
    surfaces.focused = Some(hit.0.id);
    surfaces.buttons = 1;
    surfaces.targets.reverse();
    let hit = surfaces.hit(clipped).unwrap();
    assert_eq!(hit.0.id, (1, 2));
    assert_eq!(hit.1.x, 95);
    surfaces.targets[0].interactive = false;
    assert!(surfaces.hit(clipped).is_none());
}

#[test]
fn publishing_an_input_only_change_exposes_the_page_below() {
    let mut surfaces = Surfaces {
        targets: vec![target(1), target(2)],
        ..Default::default()
    };
    let point = POINT { x: 20, y: 30 };
    let mut next = surfaces.targets.clone();
    next[1].interactive = false;
    assert_eq!(surfaces.hit(point).unwrap().0.id, (1, 2));
    surfaces.targets = next;
    assert!(!surfaces.accepts((1, 2)));
    assert_eq!(surfaces.hit(point).unwrap().0.id, (1, 1));
    surfaces.targets[0].interactive = false;
    assert!(surfaces.hit(point).is_none());
}

#[test]
fn host_focus_loss_between_down_and_up_preserves_the_webview_release() {
    let mut surfaces = Surfaces {
        targets: vec![target(7)],
        focused: Some((1, 7)),
        buttons: 1,
        ..Default::default()
    };
    // MoveFocus may precede native GotFocus, including when the window
    // manager cannot yet identify the foreground HWND.
    for handoff in [true, false] {
        assert!(!surfaces.cancel_pointer_on_host_blur(handoff));
    }
    let (target, up) = surfaces.hit(POINT { x: 73, y: 37 }).unwrap();
    assert_eq!(target.id, (1, 7));
    assert_eq!((up.x, up.y), (63, 57));
    surfaces.buttons = 0;
    assert!(surfaces.cancel_pointer_on_host_blur(false));
}

#[test]
fn pane_change_clears_hover_on_previous_pane_even_when_focused() {
    // Hover only on pane 1: switching to pane 2 clears hover without blurring.
    let mut surfaces = Surfaces {
        hover: Some((1, 7)),
        ..Default::default()
    };
    assert_eq!(surfaces.pane_changed(Some(1)), (false, false));
    assert_eq!(surfaces.pane_changed(Some(2)), (false, true));
    assert_eq!(surfaces.pane_changed(None), (false, true));

    // Focused and hovered on pane 1: switching to pane 2 must request both blur and leave.
    surfaces.focused = Some((1, 7));
    surfaces.hover = Some((1, 8));
    assert_eq!(surfaces.pane_changed(Some(1)), (false, false));
    assert_eq!(surfaces.pane_changed(Some(2)), (true, true));

    // Focused on pane 1, hovered on pane 2: switching to pane 2 blurs pane 1 and keeps pane 2 hover.
    surfaces.hover = Some((2, 9));
    assert_eq!(surfaces.pane_changed(Some(2)), (true, false));
    // Switching to pane 3 clears both.
    assert_eq!(surfaces.pane_changed(Some(3)), (true, true));
}
