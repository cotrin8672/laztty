use super::*;
use laztty_core::CopyMotion;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_TAB};

#[test]
fn copy_exit_suppresses_only_its_repeats_until_the_next_press() {
    let q = u16::from(b'Q');
    assert!(matches!(
        copy_key(q, Modifiers::default(), 1, false),
        Some(HistoryAction::Close)
    ));
    let mut key = ExitKey(Some(q));
    assert!(key.consumes(q, true));
    assert!(!key.consumes(VK_LEFT, true));
    assert!(key.consumes(q, true));
    assert!(!key.consumes(q, false));
    assert!(!key.consumes(q, true));
}

#[test]
fn switching_panes_closes_history_at_its_original_pane_but_keeps_the_palette() {
    let mut history = None;
    let mut palette = Some(crate::palette::CommandPalette::new(&Default::default()));
    assert!(
        Transition::PaneSwitch
            .displace(&mut history, &mut palette)
            .is_none()
    );
    assert!(palette.is_some());
    assert!(
        Transition::OpenOverlay
            .displace(&mut history, &mut palette)
            .is_none()
    );
    assert!(palette.is_none());
    for (mode, transition) in [
        (Mode::Search, Transition::PaneSwitch),
        (Mode::Copy { jump: true }, Transition::OpenOverlay),
    ] {
        history = Some((7, mode));
        let command = transition.displace(&mut history, &mut palette).unwrap();
        assert!(!command.needs_layout());
        assert!(matches!(
            command,
            Command::History {
                pane: 7,
                action: HistoryAction::Close
            }
        ));
        assert!(history.is_none());
    }
}

#[test]
fn copy_jump_target_takes_precedence_over_yank_and_quit() {
    let plain = Modifiers::default();
    for vk in *b"YQ" {
        assert!(copy_key(vk.into(), plain, 1, true).is_none());
    }
    assert!(matches!(
        copy_key(b'Y'.into(), plain, 1, false),
        Some(HistoryAction::Yank)
    ));
    assert!(matches!(
        copy_key(b'Q'.into(), plain, 1, false),
        Some(HistoryAction::Close)
    ));
    assert!(matches!(
        copy_key(VK_ESCAPE, plain, 1, true),
        Some(HistoryAction::CopyMode {
            command: CopyCommand::CancelJump,
            ..
        })
    ));
    assert!(matches!(
        copy_key(VK_LEFT, plain, 3, false),
        Some(HistoryAction::CopyMode {
            command: CopyCommand::Motion(CopyMotion::Left),
            repeats: 3,
            ..
        })
    ));
    let shift = Modifiers {
        shift: true,
        ..plain
    };
    assert!(matches!(
        copy_key(VK_TAB, shift, 1, false),
        Some(HistoryAction::CopyMode {
            command: CopyCommand::Motion(CopyMotion::SemanticLeft),
            ..
        })
    ));
}

#[test]
fn search_preserves_repeat_count_and_page_direction_and_avoids_altgr() {
    let plain = KeyModifiers::default();
    assert!(matches!(
        search_control(VK_ESCAPE, plain, 1),
        Some(HistoryAction::Close)
    ));
    assert!(matches!(
        search_control(VK_BACK, plain, 4),
        Some(HistoryAction::Backspace(4))
    ));
    let ctrl = KeyModifiers {
        ctrl: true,
        ..plain
    };
    for (vk, forward, by_page) in [
        (VK_UP, false, false),
        (VK_RETURN, false, false),
        (VK_DOWN, true, false),
        (VK_NEXT, true, true),
        (VK_PRIOR, false, true),
        (b'N'.into(), true, false),
        (b'P'.into(), false, false),
    ] {
        assert!(
            matches!(search_control(vk, ctrl, 1), Some(HistoryAction::Step {newer, page}) if newer == forward && page == by_page)
        );
    }
    assert!(matches!(
        search_control(b'R'.into(), ctrl, 1),
        Some(HistoryAction::Cycle)
    ));
    assert!(matches!(
        search_control(b'U'.into(), ctrl, 1),
        Some(HistoryAction::ClearQuery)
    ));
    assert!(search_control(b'R'.into(), KeyModifiers { alt: true, ..ctrl }, 1).is_none());
}
