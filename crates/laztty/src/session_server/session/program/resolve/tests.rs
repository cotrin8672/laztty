use super::*;
use crate::session_server::{
    persistence::VerificationSummary,
    session::{
        DormantState, PaneKind, Session,
        program::Plan,
        recovery::tests::{command, paused},
    },
};
use crate::session_wire::Command;
use std::fs;

fn copy_exe(path: &Path) {
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    fs::copy(system.join("System32/whoami.exe"), path).unwrap();
}

fn fixture(root: &Path) -> (Lookup, ProgramRule) {
    let image = root.join("tool.exe");
    copy_exe(&image);
    let cwd = root.join("project");
    fs::create_dir(&cwd).unwrap();
    let record = Resume {
        record_id: "a".repeat(32),
        confirm: false,
        argv: vec![
            "tool".into(),
            "resume".into(),
            "bdfeb268-1882-4c41-a433-3bb3acbce627".into(),
        ],
        cwd: None,
        cwd_source: CwdSource::Default,
        owner_kind: OwnerKind::Root,
        reported_at: 1,
        exit_state: ExitState::Running,
        verification_summary: VerificationSummary {
            image: image.clone(),
            relationship: Relationship::Root,
        },
    };
    let lookup = Lookup {
        record: Arc::new(record),
        saved: cwd,
        default: root.to_owned(),
        path: Some(root.to_str().unwrap().into()),
    };
    let rule = ProgramRule {
        image: image.to_str().unwrap().into(),
        cwd_under: root.to_str().unwrap().into(),
        args: vec![
            ProgramArgument::Literal("resume".into()),
            ProgramArgument::Uuid,
        ],
    };
    (lookup, rule)
}

#[test]
fn shell_image_requires_a_supported_interactive_command_and_an_explicit_search_directory() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("pwsh.exe");
    copy_exe(&path);
    let absolute = path.to_str().unwrap().to_owned();
    let shell = ShellImage::configured(&[absolute.clone(), "-NoProfile".into()], None).unwrap();
    assert!(shell.matches(&path));
    assert!(ShellImage::configured(&[absolute, "-Command".into()], None).is_none());
    assert!(ShellImage::configured(&["pwsh".into()], Some(";.;relative")).is_none());
    assert!(ShellImage::configured(&["pwsh".into()], None).is_none());
}

#[test]
fn bare_name_uses_only_the_supplied_absolute_path_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut lookup, rule) = fixture(tmp.path());
    let alternate = lookup.saved.join("tool.exe");
    copy_exe(&alternate);
    let first = lookup.resolve();
    assert_eq!(first.image, canonical(Path::new(&rule.image)));
    assert!(first.unchanged(&lookup));
    lookup.path = Some(format!(
        ";.;relative;{};{}",
        lookup.saved.display(),
        tmp.path().display()
    ));
    assert_eq!(lookup.resolve().image, canonical(&alternate));
    assert!(!first.unchanged(&lookup));
    assert!(
        !lookup
            .resolve()
            .allowed(&lookup, std::slice::from_ref(&rule))
    );
    lookup.path = Some(";.;relative".into());
    assert!(lookup.resolve().image.is_none());
    lookup.path = None;
    Arc::make_mut(&mut lookup.record).argv[0] = rule.image;
    assert!(lookup.resolve().image.is_some());
    lookup.path = Some(tmp.path().display().to_string());
    fs::write(tmp.path().join("fake.exe"), "not a binary").unwrap();
    for invalid in [
        "",
        "tool.",
        "tool.cmd",
        "tool.ps1",
        "fake.exe",
        r".\tool.exe",
        "C:tool.exe",
        r"\\server\share\tool.exe",
    ] {
        Arc::make_mut(&mut lookup.record).argv[0] = invalid.into();
        let rejected = lookup.resolve();
        assert!(
            rejected.image.is_none() && rejected.reason.is_some(),
            "{invalid}"
        );
    }
}

#[test]
fn reported_directory_never_falls_back_and_other_sources_do() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut lookup, _) = fixture(tmp.path());
    let saved = directory(&lookup.saved).unwrap();
    let record = Arc::make_mut(&mut lookup.record);
    record.cwd_source = CwdSource::Reported;
    record.cwd = Some(tmp.path().join("gone"));
    let missing = lookup.resolve();
    assert!(missing.image.is_none() && !missing.unchanged(&lookup));
    Arc::make_mut(&mut lookup.record).cwd_source = CwdSource::Owner;
    assert_eq!(lookup.resolve().cwd, saved);
    fs::remove_dir(&saved).unwrap();
    assert_eq!(lookup.resolve().cwd, directory(tmp.path()).unwrap());
}

#[test]
fn rechecks_file_and_directory_identity_even_at_the_same_path() {
    let tmp = tempfile::tempdir().unwrap();
    let (lookup, rule) = fixture(tmp.path());
    let before = lookup.resolve();
    assert!(before.unchanged(&lookup));
    assert!(fs::rename(&rule.image, tmp.path().join("old.exe")).is_err());
    assert!(
        fs::OpenOptions::new()
            .write(true)
            .open(&rule.image)
            .is_err()
    );
    drop(before);
    fs::rename(&rule.image, tmp.path().join("old.exe")).unwrap();
    copy_exe(Path::new(&rule.image));
    let replaced = lookup.resolve();
    assert!(replaced.unchanged(&lookup));
    fs::rename(&lookup.saved, tmp.path().join("old-project")).unwrap();
    fs::create_dir(&lookup.saved).unwrap();
    assert!(!replaced.unchanged(&lookup));
}

fn paused_job(root: &Path) -> (Session, Plan) {
    let (mut lookup, _) = fixture(root);
    let record = Arc::make_mut(&mut lookup.record);
    record.owner_kind = OwnerKind::Job;
    record.verification_summary.relationship = Relationship::DirectShellChild;
    let resolved = lookup.resolve();
    let session = paused();
    session.attach(1, true, true).unwrap();
    session.focus_window(1, true, 1, false).unwrap();
    let plan = {
        let mut guard = session.lock_live();
        let live = guard.as_mut().unwrap();
        let recovery = live.recovery.as_mut().unwrap();
        recovery.candidates.insert(0, lookup.record.clone());
        recovery.register(0, PaneKind::Local);
        Plan {
            pane: 0,
            layout: live.layout_revision,
            resolved,
            lookup,
        }
    };
    (session, plan)
}

fn check_cancel_visibility(session: &Session, layout: u64) {
    {
        let guard = session.lock_live();
        let r = guard.as_ref().unwrap().recovery.as_ref().unwrap();
        assert_eq!(r.state_for_view(0, 1), DormantState::PreparingShell);
        assert_eq!(r.state_for_view(0, 2), DormantState::Starting);
    }
    let cancel =
        |id, revision| session.command(id, Some(revision), None, Command::CancelPreparation(0));
    assert!(cancel(2, layout).is_err());
    assert!(cancel(1, layout + 1).is_err());
    session
        .frozen
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(cancel(1, layout).is_err());
    session
        .frozen
        .store(false, std::sync::atomic::Ordering::Release);
    command(session, Command::FocusTab(1));
    let current = || session.lock_live().as_ref().unwrap().layout_revision;
    assert!(cancel(1, current()).is_err());
    command(session, Command::FocusTab(0));
}

fn split_beside_job(session: &Session) -> u64 {
    command(
        session,
        Command::Open {
            split: Some(laztty_session::Direction::Right),
            argv: vec!["cmd.exe".into(), "/d".into(), "/q".into()],
            cwd: None,
        },
    );
    let guard = session.lock_live();
    let live = guard.as_ref().unwrap();
    assert_ne!(live.views[&1].location.pane, 0);
    live.layout_revision
}

#[test]
fn cancellation_after_hook_arrival_drops_the_job_and_allows_retry() {
    use std::sync::mpsc;
    let tmp = tempfile::tempdir().unwrap();
    let (session, mut plan) = paused_job(tmp.path());
    session.attach(2, true, true).unwrap();
    session.focus_window(2, true, 1, false).unwrap();
    let (hook, peer) = mpsc::channel::<()>();
    let prepared = session
        .prepare_program(Some(1), &mut plan, |_, plan, active| {
            check_cancel_visibility(&session, plan.layout);
            let layout = split_beside_job(&session);
            let cancel =
                |view| session.command(view, Some(layout), None, Command::CancelPreparation(0));
            assert!(cancel(2).is_err());
            // The wait has accepted the hook. Cancellation wins the live lock
            // before the worker can hand the ready job to the claim step.
            assert!(active());
            cancel(1).unwrap();
            assert!(!active());
            assert!(cancel(1).is_err());
            assert!(session.lock_live().as_ref().unwrap().lookup(0).is_none());
            Ok(Some(hook))
        })
        .unwrap();
    assert!(prepared.is_none());
    assert_eq!(peer.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    {
        let guard = session.lock_live();
        let live = guard.as_ref().unwrap();
        assert!(live.mux.terminal(0).is_none());
        assert_eq!(
            live.lookup(0).unwrap().record.record_id,
            plan.lookup.record.record_id
        );
    }
    command(&session, Command::InspectProgram(0));
    assert!(session.take_program_prompt(1).unwrap().job);
    session.close().unwrap();
}

#[test]
fn approved_job_survives_resize_and_split_in_its_window() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, mut plan) = paused_job(tmp.path());
    session.attach(2, true, true).unwrap();
    session.focus_window(2, true, 1, false).unwrap();

    let prepared = session
        .prepare_program(Some(1), &mut plan, |_, _, active| {
            command(
                &session,
                Command::Resize {
                    grid: (60, 17),
                    cell_px: (8, 16),
                },
            );
            assert!(active(), "resize interrupted an approved job");
            split_beside_job(&session);
            assert!(active(), "split interrupted an approved job");
            Ok(Some(()))
        })
        .unwrap();
    assert!(matches!(prepared, Some((_, Some(())))));
    let current = || {
        session
            .lock_live()
            .as_ref()
            .unwrap()
            .current(Some(1), &plan)
    };
    assert!(current(), "claim rejected the original visible pane");
    // Another owner still sees this tab, but did not approve the job.
    command(&session, Command::FocusTab(1));
    assert!(!current());
    command(&session, Command::FocusTab(0));
    assert!(current());
    session.focus_window(1, false, 2, false).unwrap();
    assert!(!current());
    session.close().unwrap();
}

#[test]
fn resizing_expires_an_unanswered_offer_but_not_automatic_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, plan) = paused_job(tmp.path());
    let check = |automatic, manual| {
        let guard = session.lock_live();
        let live = guard.as_ref().unwrap();
        assert_eq!(live.current(None, &plan), automatic);
        assert_eq!(live.current_offer(1, &plan), manual);
    };
    check(true, true);
    command(
        &session,
        Command::Resize {
            grid: (60, 17),
            cell_px: (8, 16),
        },
    );
    check(true, false);
    command(&session, Command::FocusTab(1));
    check(false, false);
    command(&session, Command::FocusTab(0));
    check(true, false);
    command(&session, Command::ClosePane(0));
    check(false, false);
    session.close().unwrap();
}

#[test]
fn automatic_resume_requires_matching_evidence_boundary_and_exact_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut lookup, mut rule) = fixture(tmp.path());
    let allowed = |lookup: &Lookup, rule: &ProgramRule| {
        lookup.resolve().allowed(lookup, std::slice::from_ref(rule))
    };
    assert!(allowed(&lookup, &rule));
    let sibling = tmp.path().join("proj");
    fs::create_dir(&sibling).unwrap();
    rule.cwd_under = sibling.to_str().unwrap().into();
    assert!(!allowed(&lookup, &rule));
    rule.cwd_under = lookup.saved.to_str().unwrap().into();
    assert!(allowed(&lookup, &rule));
    // Ask has no rules: even an otherwise fully verified candidate needs consent.
    assert!(!lookup.resolve().allowed(&lookup, &[]));
    let record = Arc::make_mut(&mut lookup.record);
    record.owner_kind = OwnerKind::Job;
    record.verification_summary.relationship = Relationship::DirectShellChild;
    assert!(allowed(&lookup, &rule));
    for change in [
        (|r: &mut Resume| r.confirm = true) as fn(&mut Resume),
        |r| r.exit_state = ExitState::ExitPending,
        |r| r.verification_summary.relationship = Relationship::Other,
        |r| r.verification_summary.image = PathBuf::from("tool.exe"),
        |r| r.argv.push("--extra".into()),
        |r| r.argv.swap(1, 2),
        |r| r.argv[2] = "invalid".into(),
        |r| r.argv[2] = "a".repeat(32),
    ] {
        let mut changed = lookup.clone();
        change(Arc::make_mut(&mut changed.record));
        assert!(!allowed(&changed, &rule));
    }
}

#[test]
fn approval_never_overrides_recorded_owner_or_shutdown_evidence() {
    use ExitState::{ExitPending, Running};
    use OwnerKind::{Job, Root};
    use Relationship::{DirectShellChild, Other, Root as RootRelation};
    let dir = tempfile::tempdir().unwrap();
    let (mut lookup, rule) = fixture(dir.path());
    let rules = std::slice::from_ref(&rule);
    let resolved = lookup.resolve();
    // This only compares evidence against a rule: the fixture is never launched.
    for (owner, relation, pair_ok) in [
        (Root, RootRelation, true),
        (Root, DirectShellChild, false),
        (Root, Other, false),
        (Job, RootRelation, false),
        (Job, DirectShellChild, true),
        (Job, Other, false),
    ] {
        for (confirm, exit, clean_record) in [
            (false, Running, true),
            (true, Running, false),
            (false, ExitPending, false),
            (true, ExitPending, false),
        ] {
            let rec = Arc::make_mut(&mut lookup.record);
            rec.owner_kind = owner;
            rec.verification_summary.relationship = relation;
            rec.confirm = confirm;
            rec.exit_state = exit;
            assert_eq!(
                resolved.candidate_image(&lookup).is_some(),
                pair_ok && clean_record,
                "a Lua callback must not receive an unverified candidate"
            );
            assert_eq!(
                resolved.allowed(&lookup, rules),
                pair_ok && clean_record,
                "{owner:?}/{relation:?} confirm={confirm} {exit:?}"
            );
            assert!(
                !resolved.allowed(&lookup, &[]),
                "ask never authorizes a launch"
            );
        }
    }
}

#[test]
fn matching_rule_does_not_approve_another_image_or_a_missing_reported_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (mut lookup, rule) = fixture(dir.path());
    let rules = std::slice::from_ref(&rule);
    let sibling = dir.path().join("another");
    fs::create_dir(&sibling).unwrap();
    let same_basename = sibling.join("tool.exe");
    copy_exe(&same_basename);
    assert!(lookup.resolve().allowed(&lookup, rules));
    let original = lookup.record.verification_summary.image.clone();
    Arc::make_mut(&mut lookup.record).verification_summary.image = same_basename;
    assert!(!lookup.resolve().allowed(&lookup, rules));
    let record = Arc::make_mut(&mut lookup.record);
    record.verification_summary.image = original;
    record.cwd_source = CwdSource::Reported;
    record.cwd = Some(dir.path().join("missing"));
    assert!(!lookup.resolve().allowed(&lookup, rules));
}
