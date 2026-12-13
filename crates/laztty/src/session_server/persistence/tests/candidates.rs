use super::*;
use laztty_session::PaneKind;

fn candidate(id: u64) -> Arc<Resume> {
    Arc::new(Resume {
        record_id: format!("{id:032x}"),
        confirm: false,
        argv: vec!["editor.exe".into(), String::new(), format!("作業 {id}")],
        cwd: Some("C:/work".into()),
        cwd_source: CwdSource::Reported,
        owner_kind: OwnerKind::Job,
        reported_at: id,
        exit_state: ExitState::Running,
        verification_summary: VerificationSummary {
            image: "C:/bin/editor.exe".into(),
            relationship: Relationship::DirectShellChild,
        },
    })
}

fn save(writer: &Writer, candidates: Candidates) -> Result<()> {
    writer
        .save_with_candidates(Some(layout(())), true, candidates)?
        .wait()
}

fn reopen(store: &Store) -> Writer {
    let dir = store.lookup(NAME).unwrap().unwrap();
    mark_departed(store, &dir);
    let target = store.list_recoverable().unwrap().remove(0).target;
    store.recover_session(&target).unwrap().1
}

#[test]
fn recovery_takes_candidates_once_and_off_clears_the_next_recovery() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let mut writer = store.create(NAME).unwrap();
    assert!(writer.take_candidates().is_empty());
    let original = Candidates::from([(0, candidate(1))]);
    save(&writer, original.clone()).unwrap();
    drop(writer);

    let mut writer = reopen(&store);
    assert_eq!(writer.take_candidates(), original);
    assert!(writer.take_candidates().is_empty());
    // Recovery in off mode persists the layout with no resume records.
    save(&writer, Candidates::new()).unwrap();
    drop(writer);
    let mut writer = reopen(&store);
    assert!(writer.take_candidates().is_empty());
    let saved = store.saved(NAME);
    assert_eq!(saved.last_run_epoch, 3);
    let pane = &saved.layout.as_ref().unwrap().panes[0];
    assert_eq!(pane.start_dir, PathBuf::from("C:/work"));
    assert!(pane.data.resume.is_none());
}

#[test]
fn candidates_are_replaced_by_pane_id_across_tab_changes_and_closure() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let writer = store.create(NAME).unwrap();
    let mut mux = Multiplexer::new((), (80, 24), "C:/first".into(), "shell".into());
    let first = mux.active_id();
    let second = mux.add_tab((), "C:/second".into(), "shell".into());
    let write = |mux: &Multiplexer<()>, candidates| {
        let snapshot = mux.snapshot((mux.active_tab_id().unwrap(), mux.active_id()), |_, _| ());
        writer
            .save_with_candidates(Some(snapshot), true, candidates)
            .unwrap()
            .wait()
            .unwrap();
    };
    write(
        &mux,
        Candidates::from([(first, candidate(1)), (second, candidate(2))]),
    );
    let mut replacement = candidate(3);
    Arc::make_mut(&mut replacement).exit_state = ExitState::ExitPending;
    let current = Candidates::from([(first, replacement.clone())]);
    write(&mux, current.clone());
    let saved = store.saved(NAME).layout.unwrap();
    assert_eq!(saved.last_location.1, second);
    for pane in saved.panes {
        let expected = (pane.id == first).then_some(replacement.as_ref());
        assert_eq!(pane.data.resume.as_ref(), expected);
    }
    // A late notification for a removed pane must never migrate to its sibling.
    drop(mux.close_pane(first));
    write(&mux, current);
    drop(writer);
    let saved = store.saved(NAME).layout.unwrap();
    assert_eq!(saved.panes.len(), 1);
    assert_eq!(saved.panes[0].id, second);
    assert!(saved.panes[0].data.resume.is_none());
}

#[test]
fn concurrent_layout_cannot_publish_a_failed_discard_or_undo_a_successful_one() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let writer = store.create(NAME).unwrap();
    let old = candidate(1);
    let snapshot = Candidates::from([(0, old.clone())]);
    save(&writer, snapshot.clone()).unwrap();

    let blocker = block_index(&store);
    let pending = writer.discard(layout(()), snapshot.clone(), 0).unwrap();
    assert!(pending.wait().is_err());
    drop(blocker);
    // The retry runs without a compensating edit from the session.
    let deadline = Instant::now() + Duration::from_secs(10);
    while store.saved(NAME).saved_generation == 1 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let saved = store.saved(NAME).layout.unwrap();
    assert_eq!(saved.panes[0].data.resume.as_ref(), Some(old.as_ref()));
    assert!(saved.panes[0].data.last_attempt.is_none());

    let pending = writer.discard(layout(()), snapshot.clone(), 0).unwrap();
    save(&writer, snapshot.clone()).unwrap();
    pending.wait().unwrap();
    let saved = store.saved(NAME).layout.unwrap();
    assert!(saved.panes[0].data.resume.is_none());
    assert!(
        writer
            .discard(layout(()), snapshot, 0)
            .unwrap()
            .wait()
            .is_err()
    );
    let new = candidate(2);
    save(&writer, Candidates::from([(0, new.clone())])).unwrap();
    let saved = store.saved(NAME).layout.unwrap();
    assert_eq!(saved.panes[0].data.resume.as_ref(), Some(new.as_ref()));
}

#[test]
fn failed_clear_retries_the_empty_set_without_another_layout_edit() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let writer = store.create(NAME).unwrap();
    let old = candidate(1);
    save(&writer, Candidates::from([(0, old.clone())])).unwrap();
    let blocker = block_index(&store);
    assert!(save(&writer, Candidates::new()).is_err());
    let before = store.saved(NAME);
    assert_eq!(before.saved_generation, 1);
    assert_eq!(
        before.layout.unwrap().panes[0].data.resume.as_ref(),
        Some(old.as_ref())
    );
    drop(blocker);

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let saved = store.saved(NAME);
        if saved.saved_generation > 1 {
            assert_eq!(saved.saved_generation, 2);
            assert!(saved.layout.unwrap().panes[0].data.resume.is_none());
            break;
        }
        assert!(Instant::now() < deadline, "candidate clear did not commit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn newer_snapshot_supersedes_a_failed_candidate_and_pending_layout() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let writer = store.create(NAME).unwrap();
    save(&writer, Candidates::new()).unwrap();
    let blocker = block_index(&store);
    assert!(save(&writer, Candidates::from([(0, candidate(1))])).is_err());
    drop(blocker);
    writer
        .save_with_candidates(
            Some(layout(())),
            false,
            Candidates::from([(0, candidate(2))]),
        )
        .unwrap();
    let newest = Candidates::from([(0, candidate(3))]);
    save(&writer, newest.clone()).unwrap();
    drop(writer);
    assert_eq!(reopen(&store).take_candidates(), newest);
}

#[test]
fn invalid_candidate_cannot_replace_a_verified_generation() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let writer = store.create(NAME).unwrap();
    save(&writer, Candidates::new()).unwrap();
    let before = store.saved(NAME);
    let mut ssh = layout(());
    ssh.panes[0].kind = PaneKind::SshPlaceholder;
    let error = writer
        .save_with_candidates(Some(ssh), true, Candidates::from([(0, candidate(1))]))
        .unwrap()
        .wait()
        .unwrap_err();
    assert!(format!("{error:#}").contains("SSH placeholder retains local state"));
    drop(writer);
    assert_eq!(store.saved(NAME), before);
}
