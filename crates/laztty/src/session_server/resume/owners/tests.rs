use super::{
    super::{
        inspector::Inspector,
        protocol::{Authenticated, authenticate},
        tests::{KEY, signed},
    },
    MAX_OWNERS, Owners,
};
use std::{
    io,
    os::windows::process::CommandExt,
    process::{self, Command, Stdio},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const REPORT: &str = "argv=bnZpbQ==";

fn report(pid: u32, time: u64, tail: &str) -> Authenticated {
    authenticate(signed(pid, time, tail).into_bytes(), KEY.as_bytes()).unwrap()
}

// Use a real, live process handle while varying the process tree and birth times.
fn apply(owners: &mut Owners, path: &[u32], created: u64, time: u64, tail: &str) {
    let pid = *path.last().unwrap();
    owners.apply(&report(pid, time, tail), time, |requested| {
        assert_eq!(requested, pid);
        let current = process::id();
        let mut identity = Inspector::new(current)?.inspect(current)?;
        identity.ancestry = path.to_vec();
        identity.created = created;
        Ok(identity)
    });
}

fn selected(owners: &Owners) -> Option<(u32, bool)> {
    owners
        .choice()
        .map(|choice| (choice.pid, choice.record.confirm))
}

#[test]
fn ancestor_hides_newer_descendants_before_independent_branches_compete() {
    let mut owners = Owners::default();
    apply(&mut owners, &[1, 2], 20, 100, REPORT);
    apply(&mut owners, &[1, 2, 4], 40, 101, REPORT);
    assert_eq!(selected(&owners), Some((2, false)));
    apply(&mut owners, &[1, 3], 30, 102, REPORT);
    apply(&mut owners, &[1, 2, 4], 40, 103, REPORT);
    assert_eq!(selected(&owners), Some((3, true)));
    apply(&mut owners, &[1, 2], 20, 104, REPORT);
    assert_eq!(selected(&owners), Some((2, true)));
    apply(&mut owners, &[1], 10, 105, REPORT);
    assert_eq!(selected(&owners), Some((1, false)));
    apply(&mut owners, &[1], 10, 106, "clear=1");
    apply(&mut owners, &[1, 2], 20, 106, "clear=1");
    assert_eq!(selected(&owners), Some((4, true)));

    // This new process has the old ancestor's PID but was born after 4.
    apply(&mut owners, &[1, 2], 50, 107, REPORT);
    apply(&mut owners, &[1, 3], 30, 108, "clear=1");
    assert_eq!(selected(&owners), Some((2, true)));
}

#[test]
fn failed_inspection_invalidates_the_record_and_blocks_older_reports() {
    let mut owners = Owners::default();
    apply(&mut owners, &[1], 10, 100, REPORT);
    assert_eq!(selected(&owners), Some((1, false)));
    owners.apply(&report(1, 101, REPORT), 101, |_| {
        Err(io::ErrorKind::PermissionDenied.into())
    });
    assert_eq!(selected(&owners), None);
    apply(&mut owners, &[1], 10, 100, REPORT);
    assert_eq!(selected(&owners), None);
}

#[test]
fn only_valid_changes_notify_and_clear_prevents_replay() {
    let mut owners = Owners::default();
    apply(&mut owners, &[1, 2], 20, 99, REPORT);
    apply(&mut owners, &[1], 10, 99, REPORT);
    let before = owners.choice();
    assert_eq!(selected(&owners), Some((1, false)));
    apply(&mut owners, &[1], 10, 100, REPORT);
    assert!(owners.choice() == before);
    apply(&mut owners, &[1], 10, 99, "clear=1");
    assert!(owners.choice() == before);
    apply(&mut owners, &[1], 10, 101, "clear=1");
    apply(&mut owners, &[1], 10, 100, REPORT);
    assert_eq!(selected(&owners), Some((2, false)));
    apply(&mut owners, &[1], 10, 101, REPORT);
    assert_eq!(selected(&owners), Some((1, false)));
    apply(&mut owners, &[1], 10, 102, "argv=%%%");
    apply(&mut owners, &[1], 10, 101, REPORT);
    assert_eq!(selected(&owners), Some((2, false)));
    assert_eq!(owners.choice().unwrap().record.argv, ["nvim"]);
}

#[test]
fn a_reused_pid_cannot_reuse_the_previous_process_claim() {
    let mut owners = Owners::default();
    apply(&mut owners, &[1], 10, 100, REPORT);
    let original = owners.choice().unwrap().record;
    apply(&mut owners, &[1], 20, 100, REPORT);
    let replacement = owners.choice().unwrap().record;
    assert_ne!(original.record_id, replacement.record_id);
}

#[test]
fn stale_tombstones_make_room_without_evicting_active_owners() {
    let mut owners = Owners::default();
    apply(&mut owners, &[1], 10, 100, REPORT);
    for pid in 2..=MAX_OWNERS as u32 {
        apply(&mut owners, &[pid], 20, 100, "clear=1");
    }
    apply(&mut owners, &[1], 10, 100, "argv=Yg==");
    assert_eq!(owners.choice().unwrap().record.argv, ["b"]);
    apply(&mut owners, &[1000], 30, 160, REPORT);
    assert_eq!(owners.entries.len(), MAX_OWNERS);
    assert_eq!(selected(&owners), Some((1, false)));
    apply(&mut owners, &[1000], 30, 161, REPORT);
    assert_eq!(owners.entries.len(), 2);
    assert_eq!(selected(&owners), Some((1000, true)));
    assert!(owners.entries[&1].live.is_some());
}

#[test]
fn only_the_direct_child_of_a_verified_shell_gets_the_shell_relationship() {
    use super::Relationship;
    let relationship = |verified, ancestry: &[u32]| {
        let mut owners = Owners::new(verified);
        apply(&mut owners, ancestry, 10, 100, REPORT);
        owners
            .choice()
            .unwrap()
            .record
            .verification_summary
            .relationship
    };
    assert_eq!(relationship(true, &[1]), Relationship::Root);
    assert_eq!(relationship(true, &[1, 2]), Relationship::DirectShellChild);
    assert_eq!(relationship(true, &[1, 2, 3]), Relationship::Other);
    assert_eq!(relationship(false, &[1, 2]), Relationship::Other);
}

#[test]
fn child_exit_requires_confirmation_until_two_seconds_after_observation() {
    use super::{ExitState, OwnerKind, Relationship};
    let inspector = Inspector::new(process::id()).unwrap();
    let mut child = Command::new("cmd.exe")
        .args(["/d", "/q"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut owners = Owners::default();
    owners.apply(&report(pid, 100, REPORT), 100, |pid| inspector.inspect(pid));
    assert_eq!(selected(&owners), Some((pid, false)));
    let running = owners.choice().unwrap().record;
    assert_eq!(running.owner_kind, OwnerKind::Job);
    assert_eq!(
        running.verification_summary.relationship,
        Relationship::Other
    );
    assert!(
        running
            .verification_summary
            .image
            .file_name()
            .unwrap()
            .eq_ignore_ascii_case(std::ffi::OsStr::new("cmd.exe"))
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let now = Instant::now();
    owners.refresh(now);
    assert_eq!(selected(&owners), Some((pid, true)));
    let pending = owners.choice().unwrap().record;
    assert_eq!(pending.record_id, running.record_id);
    assert_eq!(pending.exit_state, ExitState::ExitPending);
    assert_eq!(running.exit_state, ExitState::Running);
    owners.refresh(now + Duration::from_millis(1999));
    assert_eq!(selected(&owners), Some((pid, true)));
    owners.refresh(now + Duration::from_secs(2));
    assert_eq!(selected(&owners), None);
    owners.apply(&report(pid, 99, REPORT), 102, |_| unreachable!());
}
