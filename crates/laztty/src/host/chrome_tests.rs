use super::is_window_drag_chord;
use laztty_terminal_api::Modifiers;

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
