use super::{Inspector, Process};
use std::{
    os::windows::process::CommandExt,
    process::{self, Command, Stdio},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

#[test]
fn every_link_must_belong_to_the_same_user_and_predate_its_child() {
    let mut inspector = Inspector::new(process::id()).unwrap();
    inspector.root_pid = 10;
    inspector.root.created = 100;
    let chain = |parent_created, same_user: bool| {
        inspector.ancestry(30, 300, [(30, 20), (20, 10)].into(), |pid| {
            assert_eq!(pid, 20);
            let mut parent = Process::open(process::id())?;
            parent.created = parent_created;
            if !same_user {
                parent.sid.clear();
            }
            Ok(parent)
        })
    };
    assert_eq!(chain(200, true).unwrap(), [10, 20, 30]);
    assert!(chain(301, true).is_err());
    assert!(chain(99, true).is_err());
    assert!(chain(200, false).is_err());
    assert!(
        inspector
            .ancestry(30, 300, [(30, 20), (20, 30)].into(), |_| unreachable!())
            .is_err()
    );
}

#[test]
fn pane_root_must_match_the_configured_image_even_if_another_has_the_same_name() {
    use crate::session_server::session::ShellImage;
    use std::{fs, path::PathBuf};

    // A deterministic, stdin-blocked test process without a dependency on
    // either supported shell's installation or profile.
    let root = tempfile::tempdir().unwrap();
    let shim = root.path().join("shims");
    fs::create_dir(&shim).unwrap();
    let image = root.path().join("nu.exe");
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    fs::copy(system.join("System32/cmd.exe"), &image).unwrap();
    fs::copy(&image, shim.join("nu.exe")).unwrap();
    let command = ["nu".to_owned(), "--no-config-file".to_owned()];
    let configured = ShellImage::configured(&command, root.path().to_str()).unwrap();
    let other = ShellImage::configured(&command, shim.to_str()).unwrap();
    let mut child = Command::new(&image)
        .args(["/d", "/q"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let inspector = Inspector::new(child.id()).unwrap();
    assert!(inspector.is_shell(&configured));
    assert!(!inspector.is_shell(&other));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn tracks_the_original_child_and_rejects_an_unrelated_tree() {
    let pid = process::id();
    let mut inspector = Inspector::new(pid).unwrap();
    let root = inspector.inspect(pid).unwrap();
    assert_eq!(root.ancestry, [pid]);
    let mut child = Command::new("cmd.exe")
        .args(["/d", "/q"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let child_pid = child.id();
    let identity = inspector.inspect(child_pid).unwrap();
    assert_eq!(identity.ancestry, [pid, child_pid]);
    assert!(identity.created >= root.created);
    assert!(!identity.exited());
    let other_tree = Inspector::new(child_pid).unwrap();
    assert!(other_tree.inspect(pid).is_err());

    // A reused parent PID now refers to a process born after the child.
    inspector.root.created = identity.created + 1;
    assert!(inspector.inspect(child_pid).is_err());
    inspector.root.created = root.created;
    inspector.root.sid.clear();
    assert!(inspector.inspect(child_pid).is_err());

    child.kill().unwrap();
    child.wait().unwrap();
    drop(child);
    assert!(identity.exited());
    assert!(!root.exited());
    assert!(other_tree.inspect(child_pid).is_err());
}
