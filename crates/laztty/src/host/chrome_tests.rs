use super::{is_window_drag_chord, status_line_contains};
use laztty_core::Modifiers;
use windows_sys::Win32::Foundation::POINT;

#[test]
fn caption_is_the_painted_bottom_row_not_the_terminal_or_partial_row_gap() {
    let hit = |x, y| status_line_contains(POINT { x, y }, (803, 617), 18);
    assert!(hit(0, 599));
    assert!(hit(802, 616));
    assert!(!hit(400, 598));
    assert!(!hit(400, 1));
    assert!(!hit(400, 0));
    assert!(!hit(-1, 600));
    assert!(!hit(803, 600));
    assert!(!hit(400, -1));
    assert!(!hit(400, 617));
}

#[test]
fn caption_geometry_follows_client_size_and_font_height() {
    let point = POINT { x: 100, y: 599 };
    assert!(status_line_contains(point, (803, 617), 18));
    assert!(!status_line_contains(point, (803, 635), 18));
    assert!(status_line_contains(point, (803, 635), 37));
    assert!(!status_line_contains(point, (803, 617), 0));
    assert!(!status_line_contains(point, (0, 617), 18));
}

#[test]
fn window_move_chords_do_not_consume_ctrl_click_or_alt_selection() {
    let chord = |shift, ctrl, alt, win| is_window_drag_chord(Modifiers { shift, ctrl, alt }, win);
    assert!(chord(true, true, false, false)); // Ctrl+Shift+left
    assert!(chord(false, false, false, true)); // Win+left
    for (shift, ctrl) in [(false, false), (true, false), (false, true)] {
        assert!(!chord(shift, ctrl, false, false));
    }
    assert!(!chord(true, false, true, false)); // Alt+Shift+left
    assert!(!chord(true, true, true, false)); // Ctrl+Alt+Shift
    assert!(!chord(true, true, false, true));
}
