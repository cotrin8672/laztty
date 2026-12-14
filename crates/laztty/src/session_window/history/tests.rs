use super::*;
use laztty_core::CopyMotion;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_TAB};

#[test]
fn only_modal_history_bindings_open_an_overlay() {
    let mut palette = Palette::default();
    let fg = Some(laztty_core::Rgb { r: 1, g: 2, b: 3 });
    palette.selection_fg = fg;
    let binding = |action| history_binding(action, &palette);
    assert!(matches!(binding(Action::Search),
        (Some(Mode::Search), HistoryAction::Search { foreground, background: None }) if foreground == fg));
    assert!(matches!(
        binding(Action::ActivateCopyMode),
        (
            Some(Mode::Copy { jump: false }),
            HistoryAction::CopyMode {
                command: CopyCommand::Start,
                repeats: 1,
                target: None
            }
        )
    ));
    assert!(matches!(
        binding(Action::CopyTo),
        (None, HistoryAction::Copy)
    ));
    assert!(matches!(
        binding(Action::CopyOrInterrupt),
        (None, HistoryAction::CopyOrInterrupt)
    ));
    assert!(matches!(
        binding(Action::ClearScrollback),
        (None, HistoryAction::ClearScrollback)
    ));
}

#[test]
fn search_intercepts_copy_and_paste_but_reserves_navigation_keys() {
    let config = crate::config::evaluate(
        std::path::Path::new("search-keys.lua"),
        r#"local laztty = require 'laztty'
            local set, act = laztty.keymap.set, laztty.action
            set('<C-x>', act.copy_to('Clipboard'))
            set('<C-c>', act.copy_or_interrupt())
            set('<C-v>', act.paste_from('Clipboard'))
            set('<C-n>', act.paste_from('Clipboard'))
            set('<C-t>', act.spawn_tab())
            return {}"#,
    )
    .unwrap();
    let keys = KeyMap::new(config.keys, config.leader).unwrap();
    let ctrl = KeyModifiers {
        ctrl: true,
        ..Default::default()
    };
    let key = |vk: u8| {
        search_key(&keys, vk.into(), ctrl, 1, || {
            panic!("unexpected clipboard read")
        })
    };
    for vk in *b"XC" {
        assert!(matches!(key(vk), Some(HistoryAction::Copy)));
    }
    assert!(matches!(
        key(b'N'),
        Some(HistoryAction::Step {
            newer: true,
            page: false
        })
    ));
    assert!(key(b'T').is_none());
    assert!(
        matches!(search_key(&keys, b'V'.into(), ctrl, 2, || Some("検索".into())), Some(HistoryAction::Append(s)) if s == "検索")
    );
}

#[test]
fn search_commits_printable_scalars_in_one_edit_and_closes_only_on_success() {
    let mut edits = Vec::new();
    let mode = Mode::Search
        .text("a\r\n🦀", 2, |action| {
            edits.push(action);
            true
        })
        .unwrap();
    assert!(matches!(edits.as_slice(), [HistoryAction::Append(s)] if s == "aa🦀🦀"));
    let mode = mode.text("\t", 1, |_| panic!("empty query edit")).unwrap();
    assert!(matches!(
        mode.send(HistoryAction::Close, |_| false),
        Some(Mode::Search)
    ));
    assert!(mode.send(HistoryAction::Close, |_| true).is_none());
}

#[test]
fn copy_commit_consumes_exactly_one_jump_target_after_delivery() {
    let mut actions = Vec::new();
    let mode = Mode::Copy { jump: false }
        .text("f\n界qh", usize::MAX, |action| {
            actions.push(action);
            actions.len() != 2
        })
        .unwrap();
    assert!(matches!(
        actions.as_slice(),
        [
            HistoryAction::CopyMode {
                command: CopyCommand::StartJump {
                    forward: true,
                    before: false
                },
                repeats: u16::MAX,
                target: None
            },
            HistoryAction::CopyMode {
                target: Some('界'),
                repeats: 1,
                ..
            },
            HistoryAction::CopyMode {
                target: Some('q'),
                repeats: 1,
                ..
            },
            HistoryAction::CopyMode {
                command: CopyCommand::Motion(CopyMotion::Left),
                repeats: u16::MAX,
                target: None
            }
        ]
    ));
    assert!(matches!(mode, Mode::Copy { jump: false }));
    assert!(mode.send(HistoryAction::Yank, |_| true).is_none());
}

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
