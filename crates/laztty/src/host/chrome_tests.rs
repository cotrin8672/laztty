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

/// Reuse the native desktop fixture's real WindowDispatch, not a synthetic model hit.
pub(super) fn check_reentrant_grips(dispatch: &super::WindowDispatch) -> anyhow::Result<()> {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{
            GetClientRect, HTCLIENT, HTNOWHERE, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed, SW_RESTORE,
            SendMessageW, ShowWindow, WM_NCHITTEST,
        },
    };
    let hwnd = crate::gui::hwnd(&dispatch.window)?;
    // SAFETY: Only the native fixture's own live window is restored and queried.
    unsafe {
        ShowWindow(hwnd, SW_RESTORE);
        assert_eq!(IsZoomed(hwnd), 0);
        let mut rect = RECT::default();
        let mut origin = POINT::default();
        assert_ne!(GetClientRect(hwnd, &mut rect), 0);
        assert_ne!(ClientToScreen(hwnd, &mut origin), 0);
        let hits = || {
            let w = rect.right;
            let h = rect.bottom;
            [(0, 1), (w / 2, 1), (w - 1, 1), (w / 2, h / 2), (-100, -100)].map(|(x, y)| {
                let x = i16::try_from(origin.x + x).unwrap().cast_unsigned();
                let y = i16::try_from(origin.y + y).unwrap().cast_unsigned();
                let point = u32::from(x) | (u32::from(y) << 16);
                SendMessageW(hwnd, WM_NCHITTEST, 0, point as isize)
            })
        };
        let expected = [HTTOPLEFT, HTTOP, HTTOPRIGHT, HTCLIENT, HTNOWHERE].map(|h| h as isize);
        assert_eq!(hits(), expected);
        let _borrow = dispatch.model.borrow_mut();
        assert_eq!(hits(), expected);
    }
    Ok(())
}
