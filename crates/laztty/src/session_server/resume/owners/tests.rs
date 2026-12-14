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
fn unrelated_processes_cannot_reserve_slots_or_advance_timestamps() {
    for tail in ["clear=1", "argv=%%%", REPORT] {
        let mut owners = Owners::default();
        owners.apply(&report(2, 101, tail), 101, |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(owners.entries.is_empty());
        apply(&mut owners, &[1, 2], 20, 100, REPORT);
        assert_eq!(selected(&owners), Some((2, false)));
    }
}

#[test]
fn another_generation_cannot_mutate_a_pinned_owner() {
    let mut owners = Owners::default();
    apply(&mut owners, &[1, 2], 20, 100, REPORT);
    for tail in ["clear=1", "argv=%%%", "argv=Yg=="] {
        apply(&mut owners, &[1, 2], 30, 101, tail);
        assert_eq!(selected(&owners), Some((2, false)));
        assert_eq!(owners.choice().unwrap().record.argv, ["nvim"]);
    }
    // Same-second messages from the original owner remain ordered, including
    // an identical registration after a clear.
    apply(&mut owners, &[1, 2], 20, 100, "argv=Yg==");
    assert_eq!(owners.choice().unwrap().record.argv, ["b"]);
    apply(&mut owners, &[1, 2], 20, 100, "clear=1");
    assert!(owners.choice().is_none());
    apply(&mut owners, &[1, 2], 20, 100, REPORT);
    assert_eq!(owners.choice().unwrap().record.argv, ["nvim"]);
}

#[test]
fn a_pinned_owner_can_be_retired_even_if_it_has_already_exited() {
    for tail in ["clear=1", "argv=%%%"] {
        let mut owners = Owners::default();
        apply(&mut owners, &[1, 2], 20, 100, REPORT);
        apply(&mut owners, &[1, 3], 30, 100, REPORT);
        owners.apply(&report(3, 101, tail), 101, |_| {
            Err(io::ErrorKind::NotFound.into())
        });
        apply(&mut owners, &[1, 3], 30, 100, REPORT);
        assert_eq!(selected(&owners), Some((2, false)));
    }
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
    assert_eq!(
        original.record_id,
        owners.choice().unwrap().record.record_id
    );
    apply(&mut owners, &[1], 10, 101, "clear=1");
    apply(&mut owners, &[1], 20, 102, REPORT);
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
        let mut owners = Owners::new(verified, None);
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
fn only_the_approved_job_of_the_registered_hook_retains_automatic_resume() {
    use super::{Hook, JobPeer, OwnerKind, Relationship};
    let pid = process::id();
    let inspector = Inspector::new(pid).unwrap();
    let image = inspector.inspect(pid).unwrap().image().unwrap();
    let hook = Hook::default();
    let mut owners = Owners::new(true, Some(hook.clone()));
    let check = |owners: &mut Owners, path: &[u32], expected| {
        apply(owners, path, 30, 100, REPORT);
        let record = owners.choice().unwrap().record;
        assert_eq!(record.owner_kind, OwnerKind::Job);
        assert_eq!(record.verification_summary.relationship, expected);
        assert!(!record.confirm);
        apply(owners, path, 30, 100, "clear=1");
    };
    let register = |hook: &Hook, approved, created| {
        let mut peer = inspector.inspect(pid).unwrap();
        peer.ancestry = vec![1, 2];
        peer.created = created;
        assert!(hook.set((JobPeer(peer), approved)).is_ok());
    };
    check(&mut owners, &[1, 2, 3], Relationship::Other);
    register(&hook, image.clone(), 20);
    check(&mut owners, &[1, 2, 3], Relationship::DirectShellChild);
    check(&mut owners, &[4, 2, 3], Relationship::Other);
    check(&mut owners, &[1, 4, 3], Relationship::Other);
    check(&mut owners, &[1, 2, 4, 3], Relationship::Other);
    check(
        &mut Owners::new(false, Some(hook)),
        &[1, 2, 3],
        Relationship::Other,
    );
    for (approved, created) in [(image.with_file_name("other.exe"), 20), (image, 31)] {
        let hook = Hook::default();
        register(&hook, approved, created);
        check(
            &mut Owners::new(true, Some(hook)),
            &[1, 2, 3],
            Relationship::Other,
        );
    }
}

#[test]
fn child_exit_requires_confirmation_for_two_seconds_then_allows_pid_reuse() {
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
    let next_created = owners.entries[&pid].live.as_ref().unwrap().identity.created + 1;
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
    // Model PID reuse with a distinct birth time and a live process handle.
    let path = [process::id(), pid];
    apply(&mut owners, &path, next_created, 101, "argv=Yg==");
    assert_eq!(selected(&owners), Some((pid, true)));
    assert_eq!(owners.choice().unwrap().record.argv, ["nvim"]);
    owners.refresh(now + Duration::from_secs(2));
    assert_eq!(selected(&owners), None);
    owners.apply(&report(pid, 99, REPORT), 102, |_| unreachable!());
    apply(&mut owners, &path, next_created, 102, "argv=Yg==");
    owners.refresh(now + Duration::from_secs(4));
    assert_eq!(selected(&owners), Some((pid, false)));
    let replacement = owners.choice().unwrap();
    assert_eq!(
        owners.entries[&pid].live.as_ref().unwrap().identity.created,
        next_created
    );
    assert_eq!(replacement.record.argv, ["b"]);
}
