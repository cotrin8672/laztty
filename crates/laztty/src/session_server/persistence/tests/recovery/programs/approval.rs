use super::*;
use crate::session_wire::{ProgramAction, ProgramPrompt};

fn executable_candidate(store: &Store, argv: Vec<String>) {
    let mut lease = start(store);
    let mut state = lease.state.clone();
    let pane = &mut state.layout.as_mut().unwrap().panes[0];
    pane.start_dir = std::env::current_dir().unwrap();
    pane.data.resume.as_mut().unwrap().argv = argv;
    lease.commit(state).unwrap();
    mark_departed(store, &lease.dir);
}

fn inspect(view: &Attachment, revision: u64) -> Result<ProgramPrompt> {
    view.session
        .command(view.id, Some(revision), None, Command::InspectProgram(0))?;
    Ok(view.session.take_program_prompt(view.id).unwrap())
}

fn approve(view: &Attachment, prompt: &ProgramPrompt) -> Result<()> {
    view.session.command(
        view.id,
        Some(prompt.layout),
        None,
        Command::DecideProgram {
            id: prompt.id,
            action: ProgramAction::Resume,
        },
    )?;
    Ok(())
}

#[test]
fn two_window_offers_are_single_use_and_only_one_can_claim() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    executable_candidate(store, fixture().argv);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let a = view.as_ref().unwrap();
    let session = &a.session;
    let b = h.server.attach(session.clone(), true).unwrap();
    assert!(inspect(a, revision).is_err());
    session.focus_window(a.id, true, 1, false).unwrap();
    session.focus_window(b.id, true, 1, false).unwrap();
    let first = inspect(a, revision).unwrap();
    assert_eq!(first.argv, fixture().argv);
    assert!(session.take_program_prompt(a.id).is_none());
    assert!(session.take_program_prompt(b.id).is_none());
    let second = inspect(&b, revision).unwrap();
    assert_ne!(first.id, second.id);
    assert!(approve(&b, &first).is_err());
    session.focus_window(a.id, false, 2, false).unwrap();
    session.focus_window(a.id, true, 3, false).unwrap();
    assert!(approve(a, &first).is_err());
    let fresh = inspect(a, revision).unwrap();
    std::thread::scope(|scope| {
        let (writing, resume) = session.pause_choice();
        let first = scope.spawn(|| approve(a, &fresh));
        writing.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(record(store).is_some());
        assert!(approve(&b, &second).is_err());
        assert!(approve(a, &fresh).is_err());
        session.detach(a.id);
        resume.send(()).unwrap();
        first.join().unwrap().unwrap();
    });
    let mut b = Some(b);
    h.wait(&mut b, ready_pid);
    let data = pane_data(store);
    assert!(data.resume.is_none());
    assert_eq!(data.last_attempt.unwrap().outcome, model::Outcome::Claimed);
    assert_eq!(session.shell_starts_for_test(), 0);
    h.ok(&mut b, Request::Close { name: NAME.into() });
}

#[test]
fn replacing_executable_or_blocking_publication_requires_a_fresh_decision() {
    let (root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let path = root.path().join("app.exe");
    let original =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/whoami.exe");
    std::fs::copy(&original, &path).unwrap();
    executable_candidate(store, vec![path.to_str().unwrap().into()]);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let a = view.as_ref().unwrap();
    a.session.focus_window(a.id, true, 1, false).unwrap();
    let first = inspect(a, revision).unwrap();
    assert!(first.image.is_some());
    assert!(std::fs::rename(&path, root.path().join("old.exe")).is_err());
    a.session.focus_window(a.id, false, 2, false).unwrap();
    assert!(approve(a, &first).is_err());
    std::fs::rename(&path, root.path().join("old.exe")).unwrap();
    std::fs::copy(&original, &path).unwrap();
    a.session.focus_window(a.id, true, 3, false).unwrap();
    assert!(record(store).is_some());
    let next = inspect(a, revision).unwrap();
    let blocker = block_index(store);
    assert!(approve(a, &next).is_err());
    drop(blocker);
    assert!(approve(a, &next).is_err());
    assert!(record(store).is_some());
    std::fs::remove_file(&path).unwrap();
    let last = inspect(a, revision).unwrap();
    assert!(last.reason.is_some() && last.image.is_none());
    assert!(approve(a, &last).is_err());
    assert!(record(store).is_some());
    assert_eq!(a.session.shell_starts_for_test(), 0);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn panic_after_claim_launches_one_fallback_without_replaying_the_program() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    executable_candidate(store, fixture().argv);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let a = view.as_ref().unwrap();
    let session = a.session.clone();
    session.focus_window(a.id, true, 1, false).unwrap();
    let offer = inspect(a, revision).unwrap();
    session.panic_next_launch();
    assert!(approve(a, &offer).is_err());
    assert!(approve(a, &offer).is_err());
    h.wait(&mut view, ready_pid);
    assert!(record(store).is_none());
    assert_eq!(session.shell_starts_for_test(), 1);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn freeze_during_claim_defers_only_the_fallback_shell_until_cancellation() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    executable_candidate(store, fixture().argv);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let a = view.as_ref().unwrap();
    let session = a.session.clone();
    session.focus_window(a.id, true, 1, false).unwrap();
    let offer = inspect(a, revision).unwrap();
    std::thread::scope(|scope| {
        let (writing, resume) = session.pause_choice();
        let claim = scope.spawn(|| approve(a, &offer));
        writing.recv_timeout(Duration::from_secs(15)).unwrap();
        session.freeze();
        resume.send(()).unwrap();
        assert!(claim.join().unwrap().is_err());
    });
    assert!(record(store).is_none());
    assert_eq!(session.shell_starts_for_test(), 0);
    assert_eq!(
        h.snapshot(&mut view).dormant[0].state,
        DormantState::Waiting
    );
    session.thaw();
    h.wait(&mut view, ready_pid);
    assert_eq!(session.shell_starts_for_test(), 1);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn another_view_changing_the_layout_expires_an_already_delivered_offer() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    executable_candidate(store, fixture().argv);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let a = view.as_ref().unwrap();
    let mut other = Some(h.server.attach(a.session.clone(), true).unwrap());
    a.session.focus_window(a.id, true, 1, false).unwrap();
    let offer = inspect(a, revision).unwrap();
    h.command(&mut other, Some(revision), Command::NewTab);
    assert!(approve(a, &offer).is_err());
    assert!(record(store).is_some());
    assert_eq!(a.session.shell_starts_for_test(), 0);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn unsupported_shell_resumes_a_job_directly_then_opens_one_default_shell() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let mut lease = start(store);
    let mut state = lease.state.clone();
    let pane = &mut state.layout.as_mut().unwrap().panes[0];
    pane.start_dir = std::env::current_dir().unwrap();
    let record = pane.data.resume.as_mut().unwrap();
    let image = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/whoami.exe");
    record.argv = vec![image.to_str().unwrap().to_owned()];
    record.owner_kind = OwnerKind::Job;
    record.verification_summary = VerificationSummary {
        image,
        relationship: Relationship::DirectShellChild,
    };
    lease.commit(state).unwrap();
    mark_departed(store, &lease.dir);
    drop(lease);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let a = view.as_ref().unwrap();
    let session = a.session.clone();
    session.focus_window(a.id, true, 1, false).unwrap();
    let offer = inspect(a, revision).unwrap();
    assert!(offer.job);
    approve(a, &offer).unwrap();
    h.wait(&mut view, ready_pid);
    assert_eq!(session.shell_starts_for_test(), 1);
    assert_eq!(h.snapshot(&mut view).active, 0);
    assert_eq!(
        pane_data(store).last_attempt.unwrap().outcome,
        model::Outcome::Claimed
    );
    h.ok(&mut view, Request::Close { name: NAME.into() });
}
