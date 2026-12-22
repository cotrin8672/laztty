use super::*;
use std::{ffi::OsString, os::windows::ffi::OsStringExt};

#[test]
fn close_requires_a_target_and_respects_confirmation_and_scope() {
    let unexpected = |_: &str| -> Result<bool> { panic!("unexpected confirmation") };
    assert!(
        close_command(None, true, true, unexpected)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        close_command(Some(7), false, false, unexpected).unwrap(),
        Some(Command::ClosePane(7))
    ));
    for approved in [false, true] {
        let result = close_command(Some(9), true, true, |label| {
            assert!(label.contains("tab"));
            Ok(approved)
        })
        .unwrap();
        assert_eq!(result.is_some(), approved);
        if let Some(command) = result {
            assert!(matches!(command, Command::CloseTab { pane: 9 }));
        }
    }
}

#[test]
fn opening_a_tab_keeps_argument_boundaries_and_rejects_lossy_directories() {
    let launch = |cwd| {
        tab_command(crate::config::LaunchCommand {
            label: None,
            args: vec!["pwsh".into(), "two words".into()],
            cwd,
        })
    };
    assert!(matches!(launch(None), Ok(Command::Open { cwd: None, .. })));
    let path = r"C:\利用者\my project";
    assert!(
        matches!(launch(Some(path.into())), Ok(Command::Open { split: None, argv, cwd: Some(cwd) }) if cwd == path && argv == ["pwsh", "two words"])
    );
    assert!(launch(Some(OsString::from_wide(&[0xd800]).into())).is_err());
}
