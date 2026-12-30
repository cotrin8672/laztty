use super::*;
use laztty_geometry::{PixelRect, SurfacePlacement};

fn target(id: u64) -> Target {
    Target {
        id: (1, id),
        tiles: Default::default(),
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
    surfaces.targets.remove(0);
    assert!(surfaces.hit(clipped).is_none());
}

#[test]
fn only_surviving_cells_receive_input_at_original_page_coordinates() {
    let anchor = laztty_terminal_api::WebviewPlacement {
        cols: 4,
        rows: 2,
        occupied: vec![0b1001_1111],
        ..Default::default()
    };
    let mut page = target(1);
    page.tiles = super::super::layout::cell_tiles(&anchor, (25, 30));
    let surfaces = Surfaces {
        targets: vec![page],
        ..Default::default()
    };
    assert!(surfaces.hit(POINT { x: 34, y: 10 }).is_some());
    assert!(surfaces.hit(POINT { x: 35, y: 10 }).is_none());
    assert!(surfaces.hit(POINT { x: 84, y: 10 }).is_none());
    let (_, p) = surfaces.hit(POINT { x: 85, y: 10 }).unwrap();
    assert_eq!((p.x, p.y), (75, 30));
    assert!(surfaces.hit(POINT { x: 40, y: 9 }).is_some());
}

#[test]
fn removing_the_top_placement_exposes_the_page_below() {
    let mut surfaces = Surfaces {
        targets: vec![target(1), target(2)],
        ..Default::default()
    };
    let point = POINT { x: 20, y: 30 };
    assert_eq!(surfaces.hit(point).unwrap().0.id, (1, 2));
    surfaces.targets.pop();
    assert!(!surfaces.accepts((1, 2)));
    assert_eq!(surfaces.hit(point).unwrap().0.id, (1, 1));
    surfaces.targets.remove(0);
    assert!(surfaces.hit(point).is_none());
}

#[test]
fn host_blur_releases_each_captured_button_once_and_stops_dragging() {
    let (left, _, left_up) = button_message(MouseButton::Left);
    let (right, _, right_up) = button_message(MouseButton::Right);
    let mut surfaces = Surfaces {
        targets: vec![target(7)],
        focused: Some((1, 7)),
        buttons: left | right,
        ..Default::default()
    };
    let outside = POINT { x: 105, y: 20 };
    assert!(surfaces.hit(outside).is_some());
    let mut releases = Vec::new();
    // A queued capture-loss event may follow the blur.
    for _ in 0..2 {
        cancel_buttons(&mut surfaces.buttons, |kind, held| {
            releases.push((kind, held))
        });
    }
    assert_eq!(releases, [(left_up, right), (right_up, 0)]);
    assert!(!surfaces.captured());
    assert!(surfaces.hit(outside).is_none());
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
