use super::*;
use crate::{
    config::{LaunchCommand, SshLaunch},
    host::{dividers::SplitDrag, pointer_capture::AppButton},
};
use laztty_core::{MouseButton, MousePixels};
use laztty_session::{Direction, SshHost};

#[test]
fn only_terminal_gestures_block_modal_actions() {
    let mut pointer = PointerCapture::default();
    let modals = [
        Action::ActivateCopyMode,
        Action::Search,
        Action::ActivateCommandPalette,
        Action::ShowLauncher,
    ];
    assert!(modals.iter().all(|action| accepts_action(&pointer, action)));
    pointer.start_selection_drag(Default::default());
    assert!(
        modals
            .iter()
            .all(|action| !accepts_action(&pointer, action))
    );
    assert!(accepts_action(&pointer, &Action::CopyOrInterrupt));
    pointer.press_app_button(AppButton {
        pane: 1,
        button: MouseButton::Left,
        col: 0,
        row: 0,
        mods: Modifiers::default(),
        pixels: MousePixels {
            x: 0,
            y: 0,
            cell_width: 8,
            cell_height: 16,
        },
    });
    pointer.finish_selection_drag();
    assert!(
        modals
            .iter()
            .all(|action| !accepts_action(&pointer, action))
    );
    assert!(accepts_action(&pointer, &Action::PasteFrom));
    assert!(pointer.take_app_button().is_some());
    pointer.start_split_drag(SplitDrag {
        pane: 1,
        direction: Direction::Right,
    });
    assert!(modals.iter().all(|action| accepts_action(&pointer, action)));
}

#[test]
fn paste_events_keep_binary_formats_and_never_read_the_clipboard_twice() {
    let no_text = || -> Option<String> { panic!("unexpected second clipboard read") };
    let snapshot = || {
        Some(vec![ClipboardData {
            mime: "image/png",
            bytes: vec![0, 255],
        }])
    };
    let Some(Paste::Formats(formats)) = read_paste(true, snapshot, no_text) else {
        panic!("missing clipboard formats");
    };
    assert_eq!(formats.len(), 1);
    assert_eq!(formats[0].mime, "image/png");
    assert_eq!(formats[0].bytes, [0, 255]);
    assert!(read_paste(true, || Some(Vec::new()), no_text).is_none());
}

#[test]
fn plain_paste_distinguishes_unavailable_and_empty_text() {
    let no_snapshot = || -> Option<Vec<ClipboardData>> { panic!("paste events disabled") };
    assert!(read_paste(false, no_snapshot, || None).is_none());
    assert!(matches!(
        read_paste(false, no_snapshot, || Some(String::new())),
        Some(Paste::Text(text)) if text.is_empty()
    ));
    assert!(matches!(
        read_paste(true, || None, || Some("日本語\r\n".into())),
        Some(Paste::Text(text)) if text == "日本語\r\n"
    ));
}

#[test]
fn tab_and_window_launchers_preserve_the_selected_target() {
    let command = LaunchCommand {
        label: None,
        args: vec!["app".into(), "two words".into()],
        cwd: Some("subdir".into()),
    };
    let ssh = SshLaunch {
        host: SshHost::try_from("example".to_owned()).unwrap(),
    };
    for action in [
        Action::SpawnCommandInNewTab(command.clone()),
        Action::SpawnCommandInNewWindow(command.clone()),
    ] {
        assert!(
            matches!(launch_target(&action), Some(LaunchTarget::Command(item)) if item == &command)
        );
    }
    for action in [
        Action::SpawnSshInNewTab(ssh.clone()),
        Action::SpawnSshInNewWindow(ssh.clone()),
    ] {
        assert!(
            matches!(launch_target(&action), Some(LaunchTarget::Ssh(host)) if host == &ssh.host)
        );
    }
    assert!(launch_target(&Action::SpawnTab).is_none());
    assert!(launch_target(&Action::SpawnWindow).is_none());
}
