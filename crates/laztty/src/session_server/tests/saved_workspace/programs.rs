use super::*;
mod approval;
use crate::session_server::{Attachment, RecoveryFeatures};
use std::sync::Barrier;

fn candidate(store: &Store) {
    let mut lease = start(store);
    // Keep startup on the original directory so fallback does not cause
    // an unrelated write when we verify the decision's generation.
    let mut state = lease.state.clone();
    state.layout.as_mut().unwrap().panes[0].start_dir = std::env::current_dir().unwrap();
    lease.commit(state).unwrap();
    mark_departed(store, &lease.dir);
}

fn pane_data(store: &Store) -> PaneData {
    store
        .saved(NAME)
        .layout
        .unwrap()
        .panes
        .into_iter()
        .find(|p| p.id == 0)
        .unwrap()
        .data
}

fn record(store: &Store) -> Option<Resume> {
    pane_data(store).resume
}

fn recover(h: &Harness, ask: bool) -> Result<Option<Attachment>> {
    let mut view = None;
    let target = list(h).remove(0).target;
    let mut shell = launch();
    shell.program_resume = ask;
    let reply = h.server.recovery_request(
        &mut view,
        Request::Recover {
            target,
            launch: shell,
        },
    )?;
    assert!(matches!(reply, Reply::Ok));
    Ok(view)
}

fn pending(h: &Harness, view: &mut Option<Attachment>) -> u64 {
    let snapshot = h.snapshot(view);
    assert!(snapshot.panes.is_empty());
    assert_eq!(snapshot.dormant.len(), 1);
    assert_eq!(snapshot.dormant[0].id, 0);
    assert_eq!(snapshot.dormant[0].state, DormantState::ResumePending);
    snapshot.layout_revision
}

fn choose(view: &Attachment, revision: u64) -> Result<()> {
    let (reply, ended) =
        view.session
            .command(view.id, Some(revision), None, Command::UseShell(0))?;
    assert!(!ended && matches!(reply, Reply::Ok));
    Ok(())
}

#[test]
fn cancelling_shutdown_reopens_the_same_pending_choice_and_allows_close() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let before = store.saved(NAME);
    let session = h.server.get(NAME).unwrap();
    session.freeze();
    session.freeze();
    assert!(session.close().is_err());
    assert!(choose(view.as_ref().unwrap(), revision).is_err());
    assert!(!session.output_ready());
    assert_eq!(store.saved(NAME), before);
    session.thaw();
    session.thaw();
    assert_eq!(pending(&h, &mut view), revision);
    h.command(&mut view, Some(revision), Command::ClosePane(0));
    assert_eq!(store.saved(NAME).shutdown_state, ShutdownState::Deleted);
    session
        .shutdown(Instant::now() + Duration::from_secs(15))
        .unwrap();
    assert_eq!(store.saved(NAME).shutdown_state, ShutdownState::Deleted);
}

#[test]
fn shutdown_without_query_preserves_the_choice_and_rejects_late_close() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let before = store.saved(NAME);
    let session = h.server.get(NAME).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    session.shutdown(deadline).unwrap();
    session.shutdown(deadline).unwrap();
    session.thaw(); // A late cancellation cannot reopen a sealed writer.
    assert!(session.close().is_err());
    assert!(choose(view.as_ref().unwrap(), revision).is_err());
    assert_eq!(session.shell_starts_for_test(), 0);
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Clean);
    assert_eq!(saved.saved_generation, before.saved_generation + 1);
    assert_eq!(saved.layout, before.layout);
}

#[test]
fn elevated_ask_keeps_the_candidate_pending_until_explicit_discard() {
    let (_root, mut h) = isolated();
    h.server.elevated = || Ok(true);
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    let original = record(store).unwrap();
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    assert_eq!(record(store), Some(original));
    assert_eq!(view.as_ref().unwrap().session.shell_starts_for_test(), 0);
    choose(view.as_ref().unwrap(), revision).unwrap();
    assert!(h.wait(&mut view, ready_pid) > 0);
    assert!(record(store).is_none());
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn elevated_or_unknown_ask_allows_new_and_candidate_free_recovery() {
    type Elevation = fn() -> std::io::Result<bool>;
    for elevated in [(|| Ok(true)) as Elevation, || {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }] {
        let (_root, mut h) = isolated();
        h.server.elevated = elevated;
        let mut launch = fixture();
        launch.program_resume = true;
        let mut view = None;
        let features = RecoveryFeatures {
            workspace: true,
            program: true,
        };
        h.server
            .request_with_features(
                &mut view,
                Request::Create {
                    name: NAME.into(),
                    launch,
                },
                std::process::id(),
                features,
            )
            .unwrap();
        assert!(h.wait(&mut view, ready_pid) > 0);
        h.ok(&mut view, Request::Close { name: NAME.into() });

        let (_root, mut h) = isolated();
        h.server.elevated = elevated;
        seed(h.server.store.as_ref().unwrap(), NAME, PaneKind::Local);
        let mut view = recover(&h, true).unwrap();
        assert!(h.wait(&mut view, ready_pid) > 0);
        assert!(record(h.server.store.as_ref().unwrap()).is_none());
        h.ok(&mut view, Request::Close { name: NAME.into() });
    }
}

#[test]
fn closing_a_pending_pane_or_its_tab_saves_only_the_surviving_shell() {
    for (open, close) in [
        (
            Command::Split(laztty_session::Direction::Right),
            Command::ClosePane(0),
        ),
        (Command::NewTab, Command::CloseTab { pane: 0 }),
    ] {
        let (_root, h) = isolated();
        let store = h.server.store.as_ref().unwrap();
        candidate(store);
        let mut view = recover(&h, true).unwrap();
        let revision = pending(&h, &mut view);
        h.command(&mut view, Some(revision), open);
        let pid = h.wait(&mut view, ready_pid);
        let other = h.snapshot(&mut view);
        assert_ne!(other.active, 0);
        assert!(record(store).is_some());
        h.command(&mut view, Some(other.layout_revision), close);
        let layout = store.saved(NAME).layout.unwrap();
        assert_eq!(layout.last_location.1, other.active);
        assert_eq!(layout.panes.len(), 1);
        assert_eq!(layout.panes[0].id, other.active);
        assert!(layout.panes[0].data.resume.is_none());
        assert!(!h.server.get(NAME).unwrap().has_pending_program());
        assert_eq!(h.wait(&mut view, ready_pid), pid);
        h.ok(&mut view, Request::Close { name: NAME.into() });
    }
}

#[test]
fn closing_the_last_pending_pane_commits_deletion() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    assert!(record(store).is_some());
    h.command(&mut view, Some(revision), Command::ClosePane(0));
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Deleted);
    assert!(saved.layout.is_none());
    assert!(h.server.get(NAME).is_err());
    assert!(list(&h).is_empty());
}

#[test]
fn pending_program_survives_focus_and_layout_and_rejects_unrelated_requests() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    let original = record(store).unwrap();
    let mut view = recover(&h, true).unwrap();
    let revision = pending(&h, &mut view);
    let old = RecoveryFeatures {
        workspace: true,
        program: false,
    };
    let err = h
        .server
        .request_with_features(
            &mut None,
            Request::Attach { name: NAME.into() },
            std::process::id(),
            old,
        )
        .err()
        .unwrap();
    assert!(err.to_string().contains("update laztty"));
    let request = Request::Command {
        layout: Some(revision),
        command: Command::UseShell(0),
    };
    let err = h
        .server
        .request_with_features(
            &mut view,
            request,
            std::process::id(),
            RecoveryFeatures {
                workspace: true,
                program: true,
            },
        )
        .err()
        .unwrap();
    assert!(err.to_string().contains("session window"));
    let current = view.as_ref().unwrap();
    assert!(
        current
            .session
            .command(current.id, Some(revision), Some(0), Command::UseShell(0))
            .is_err()
    );
    h.command(&mut view, Some(revision), Command::FocusPane(0));
    pending(&h, &mut view);
    h.command(&mut view, Some(revision), Command::NewTab);
    h.wait(&mut view, ready_pid);
    let other = h.snapshot(&mut view);
    assert_ne!(other.active, 0);
    assert_ne!(other.layout_revision, revision);
    let err = choose(view.as_ref().unwrap(), other.layout_revision).unwrap_err();
    assert!(err.to_string().contains("not visible"), "{err:#}");
    assert_eq!(record(store).as_ref(), Some(&original));
    h.command(&mut view, Some(other.layout_revision), Command::FocusTab(0));
    pending(&h, &mut view);
    let err = choose(view.as_ref().unwrap(), revision).unwrap_err();
    assert!(err.to_string().contains("layout has changed"), "{err:#}");
    // Closing the other tab fences the pending focus save.
    let revision = pending(&h, &mut view);
    h.command(
        &mut view,
        Some(revision),
        Command::CloseTab { pane: other.active },
    );
    pending(&h, &mut view);
    assert_eq!(record(store), Some(original));
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn closing_while_the_choice_is_being_saved_ends_the_session_before_shell_start() {
    for close_pane in [true, false] {
        let (_root, h) = isolated();
        let store = h.server.store.as_ref().unwrap();
        candidate(store);
        let mut view = recover(&h, true).unwrap();
        let session = h.server.get(NAME).unwrap();
        let other = h.server.attach(session.clone(), true).unwrap();
        let revision = pending(&h, &mut view);
        let before = store.saved(NAME);
        std::thread::scope(|scope| {
            // Drop the sender before joining the threads if an assertion fails.
            let (writing, resume) = session.pause_choice();
            let decision = scope.spawn(|| choose(view.as_ref().unwrap(), revision));
            writing.recv_timeout(Duration::from_secs(15)).unwrap();
            let closing = scope.spawn(|| {
                if close_pane {
                    let (reply, ended) = session
                        .command(other.id, Some(revision), None, Command::ClosePane(0))
                        .unwrap();
                    assert!(ended && matches!(reply, Reply::Ok));
                } else {
                    session.close().unwrap();
                }
            });
            let deadline = Instant::now() + Duration::from_secs(15);
            while !session.ended_for_test() {
                assert!(
                    Instant::now() < deadline,
                    "close did not release the live session"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(store.saved(NAME), before);
            assert_eq!(session.shell_starts_for_test(), 0);
            resume.send(()).unwrap();
            decision.join().unwrap().unwrap();
            closing.join().unwrap();
        });
        assert_eq!(session.shell_starts_for_test(), 0);
        assert!(matches!(
            session.poll(other.id, None, None).unwrap(),
            Reply::Ended
        ));
        let saved = store.saved(NAME);
        assert_eq!(saved.saved_generation, before.saved_generation + 2);
        assert_eq!(saved.shutdown_state, ShutdownState::Deleted);
        assert!(saved.layout.is_none());
    }
}

#[test]
fn failed_choice_keeps_candidate_then_two_views_can_start_only_one_shell() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    let original = record(store).unwrap();
    let mut a = recover(&h, true).unwrap();
    let mut b = Some(h.server.attach(h.server.get(NAME).unwrap(), true).unwrap());
    let revision = pending(&h, &mut a);
    let before = store.saved(NAME);
    let blocker = block_index(store);
    let error = choose(a.as_ref().unwrap(), revision).unwrap_err();
    assert!(
        format!("{error:#}").contains("save unconfirmed"),
        "{error:#}"
    );
    assert_eq!(store.saved(NAME), before);
    pending(&h, &mut a);
    pending(&h, &mut b);
    drop(blocker);
    // Wait for the layout retry, without issuing another discard.
    let deadline = Instant::now() + Duration::from_secs(15);
    while store.saved(NAME).saved_generation == before.saved_generation {
        assert!(
            Instant::now() < deadline,
            "candidate was not restored after failed save"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(record(store).as_ref(), Some(&original));
    assert!(pane_data(store).last_attempt.is_none());
    let revision = pending(&h, &mut a);
    assert_eq!(pending(&h, &mut b), revision);
    let gate = Barrier::new(2);
    let decide = |view: &Attachment| {
        gate.wait();
        choose(view, revision)
    };
    let outcomes = std::thread::scope(|scope| {
        let first = scope.spawn(|| decide(a.as_ref().unwrap()));
        let second = decide(b.as_ref().unwrap());
        [first.join().unwrap(), second]
    });
    assert_eq!(
        outcomes.iter().filter(|r| r.is_ok()).count(),
        1,
        "{outcomes:?}"
    );
    let pid = h.wait(&mut a, ready_pid);
    assert_eq!(h.wait(&mut b, ready_pid), pid);
    assert!(choose(b.as_ref().unwrap(), revision).is_err());
    assert_eq!(h.wait(&mut a, ready_pid), pid);
    let data = pane_data(store);
    assert!(data.resume.is_none());
    let attempt = data.last_attempt.unwrap();
    assert_eq!(attempt.outcome, model::Outcome::Skipped);
    assert_eq!(attempt.record_id, original.record_id);
    assert_eq!(attempt.run_epoch, before.last_run_epoch);
    assert_eq!(h.server.get(NAME).unwrap().shell_starts_for_test(), 1);
    h.ok(&mut a, Request::Close { name: NAME.into() });
}

#[test]
fn off_recovery_removes_the_candidate_even_after_a_second_unclean_stop() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    candidate(store);
    assert!(record(store).is_some());
    let mut view = recover(&h, false).unwrap();
    assert!(record(store).is_none());
    h.wait(&mut view, ready_pid);
    check_consumed_after_restart(h, view);
}

impl Harness {
    // Called by the bundled ConPTY test. Only the owner departure is simulated.
    pub(in crate::session_server) fn check_report_after_restart(mut launch: Launch) {
        let (_root, h) = isolated();
        launch.program_resume = true;
        let view = h.server.create(NAME.into(), launch, None).unwrap();
        let store = h.server.store.as_ref().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let original = loop {
            if let Some(report) = record(store) {
                break report;
            }
            assert!(Instant::now() < deadline, "no committed ConPTY report");
            h.receive(deadline.min(Instant::now() + Duration::from_millis(25)));
        };
        assert_eq!(original.argv, ["nvim", "-S", "x"]);
        assert_eq!(original.exit_state, ExitState::Running);
        let h = restart(h, Some(view));
        let mut view = recover(&h, true).unwrap();
        let revision = pending(&h, &mut view);
        let store = h.server.store.as_ref().unwrap();
        assert_eq!(record(store).as_ref(), Some(&original));
        assert_eq!(h.server.get(NAME).unwrap().shell_starts_for_test(), 0);
        choose(view.as_ref().unwrap(), revision).unwrap();
        assert!(h.wait(&mut view, ready_pid) > 0);
        let data = pane_data(store);
        assert!(data.resume.is_none());
        let attempt = data.last_attempt.unwrap();
        assert_eq!(attempt.record_id, original.record_id);
        assert_eq!(attempt.outcome, model::Outcome::Skipped);
        check_consumed_after_restart(h, view);
    }
}

fn restart(h: Harness, view: Option<Attachment>) -> Harness {
    let store = h.server.store.as_ref().unwrap();
    let dir = store.lookup(NAME).unwrap().unwrap();
    let root = store.root.clone();
    drop(view);
    drop(h); // No Close request; preserve the latest committed tree.
    let mut restarted = Harness::new();
    let store = Store::isolated(root).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while acquire(&dir).is_err() {
        assert!(
            Instant::now() < deadline,
            "previous server still owns the workspace"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    mark_departed(&store, &dir);
    restarted.server.store = Some(store);
    restarted
}

fn check_consumed_after_restart(h: Harness, view: Option<Attachment>) {
    let epoch = h.server.store.as_ref().unwrap().saved(NAME).last_run_epoch;
    let restarted = restart(h, view);
    let mut view = recover(&restarted, true).unwrap();
    restarted.wait(&mut view, ready_pid);
    let store = restarted.server.store.as_ref().unwrap();
    assert_eq!(store.saved(NAME).last_run_epoch, epoch + 1);
    assert!(record(store).is_none());
    assert!(restarted.snapshot(&mut view).dormant.is_empty());
    restarted.ok(&mut view, Request::Close { name: NAME.into() });
}
