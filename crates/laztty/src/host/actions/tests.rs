use super::*;
use crate::config::{LaunchCommand, SshLaunch};
use laztty_session::SshHost;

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
