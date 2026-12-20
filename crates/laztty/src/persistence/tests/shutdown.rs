use super::model::Outcome;
use super::*;

fn setup() -> (tempfile::TempDir, Store, Writer, Candidates) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let mut writer = Writer::start(start(&store)).unwrap();
    let records = writer.take_candidates();
    assert!(!writer.was_clean());
    (root, store, writer, records)
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(15)
}

#[test]
fn clean_snapshot_supersedes_pending_changes_and_retains_pending_exit() {
    let (_root, store, writer, mut records) = setup();
    writer.save(Some(layout(())), false).unwrap();
    Arc::make_mut(records.get_mut(&0).unwrap()).exit_state = ExitState::ExitPending;
    let mut latest = layout(());
    latest.panes[0].start_dir = store.root.clone();
    writer
        .shutdown(latest, records.clone())
        .unwrap()
        .wait_until(deadline())
        .unwrap();
    assert!(writer.clean());
    assert!(writer.save(None, true).is_err());
    assert!(writer.save(Some(layout(())), false).is_err());
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Clean);
    let pane = &saved.layout.unwrap().panes[0];
    assert_eq!(pane.start_dir, store.root);
    assert_eq!(pane.data.resume.as_ref(), Some(records[&0].as_ref()));

    mark_departed(&store, &store.lookup(NAME).unwrap().unwrap());
    let entry = store.list_recoverable().unwrap().remove(0);
    assert_eq!(entry.reason, "clean shutdown");
    let (_, mut recovered) = store.recover_session(&entry.target).unwrap();
    assert!(recovered.was_clean());
    assert_eq!(recovered.take_candidates(), records);
    assert_eq!(store.saved(NAME).shutdown_state, ShutdownState::Running);
}

#[test]
fn failed_save_and_exit_retries_without_reopening_the_writer_for_ordinary_commands() {
    let (_root, store, writer, records) = setup();
    let before = store.saved(NAME);
    let blocker = block_index(&store);
    assert!(
        writer
            .seal(layout(()), records.clone(), true)
            .unwrap()
            .wait_until(deadline())
            .is_err()
    );
    assert!(!writer.clean());
    assert_eq!(store.saved(NAME), before);
    // A failed seal may only transition to another seal. Layout updates,
    // deletion, resume choices and queued reports must not change the disk.
    writer.save_report(layout(()), Candidates::new()).unwrap();
    for blocked in [
        writer.save(Some(layout(())), true),
        writer.save(None, true),
        writer.claim(layout(()), records.clone(), 0),
        writer.discard(layout(()), records.clone(), 0),
    ] {
        assert_eq!(
            blocked.unwrap().wait().unwrap_err().to_string(),
            "workspace is frozen pending another save"
        );
        assert_eq!(store.saved(NAME), before);
    }
    assert!(!writer.report_pending());
    drop(blocker);
    let mut latest = layout(());
    latest.panes[0].start_dir = store.root.clone();
    writer
        .seal(latest, records.clone(), true)
        .unwrap()
        .wait_until(deadline())
        .unwrap();
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Clean);
    assert_eq!(saved.saved_generation, before.saved_generation + 1);
    let pane = &saved.layout.unwrap().panes[0];
    assert_eq!(pane.data.resume.as_ref(), Some(records[&0].as_ref()));
    assert_eq!(pane.start_dir, store.root);
}

#[test]
fn clean_queued_behind_claim_cannot_resurrect_the_consumed_candidate() {
    let (_root, store, writer, records) = setup();
    let (writing, resume) = writer.pause_choice();
    let claim = writer.claim(layout(()), records.clone(), 0).unwrap();
    writing.recv_timeout(Duration::from_secs(15)).unwrap();
    let clean = writer.shutdown(layout(()), records).unwrap();
    let late_close = writer.save(None, true).unwrap();
    writer.save_report(layout(()), Candidates::new()).unwrap();
    assert!(writer.report_pending());
    let before = store.saved(NAME);
    assert!(before.layout.unwrap().panes[0].data.last_attempt.is_none());
    resume.send(()).unwrap();
    claim.wait().unwrap();
    clean.wait_until(deadline()).unwrap();
    assert!(late_close.wait().is_err());
    assert!(!writer.report_pending());
    assert!(writer.save_report(layout(()), Candidates::new()).is_err());
    assert!(!writer.report_pending());
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Clean);
    assert_eq!(saved.saved_generation, before.saved_generation + 2);
    let data = &saved.layout.unwrap().panes[0].data;
    assert!(data.resume.is_none());
    let attempt = data.last_attempt.as_ref().unwrap();
    assert_eq!(attempt.record_id, RECORD);
    assert_eq!(attempt.outcome, Outcome::Claimed);
    assert_eq!(attempt.run_epoch, saved.last_run_epoch);
}

#[test]
fn unconfirmed_claim_is_never_retried_as_a_launch_and_can_be_reselected() {
    let (_root, store, writer, records) = setup();
    writer
        .save_with_candidates(Some(layout(())), true, records.clone())
        .unwrap()
        .wait()
        .unwrap();
    let before = store.saved(NAME);
    let blocker = block_index(&store);
    assert!(
        writer
            .claim(layout(()), records.clone(), 0)
            .unwrap()
            .wait()
            .is_err()
    );
    assert_eq!(store.saved(NAME), before);
    drop(blocker);
    let until = deadline();
    while store.saved(NAME).saved_generation == before.saved_generation {
        assert!(
            Instant::now() < until,
            "retry did not preserve the pending layout"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(store.saved(NAME).layout, before.layout);
    let mut changed = records.clone();
    Arc::make_mut(changed.get_mut(&0).unwrap())
        .argv
        .push("changed".into());
    assert!(
        writer
            .claim(layout(()), changed, 0)
            .unwrap()
            .wait()
            .is_err()
    );
    writer
        .claim(layout(()), records.clone(), 0)
        .unwrap()
        .wait()
        .unwrap();
    assert!(
        writer
            .claim(layout(()), records, 0)
            .unwrap()
            .wait()
            .is_err()
    );
    let data = &store.saved(NAME).layout.unwrap().panes[0].data;
    assert!(data.resume.is_none());
    assert_eq!(
        data.last_attempt.as_ref().unwrap().outcome,
        Outcome::Claimed
    );
}

#[test]
fn unconfirmed_shutdown_does_not_report_a_clean_workspace() {
    let (_root, store, writer, records) = setup();
    let before = store.saved(NAME);
    let _blocker = block_index(&store);
    let clean = writer.shutdown(layout(()), records).unwrap();
    assert!(clean.wait_until(deadline()).is_err());
    assert!(!writer.clean());
    assert_eq!(store.saved(NAME), before);
    assert!(writer.save(None, true).is_err());
}

#[test]
fn deadline_bounds_the_wait_even_when_the_worker_is_still_writing() {
    let (_root, store, writer, records) = setup();
    let (writing, resume) = writer.pause_choice();
    let pending = writer.discard(layout(()), records.clone(), 0).unwrap();
    writing.recv_timeout(Duration::from_secs(15)).unwrap();
    let clean = writer.shutdown(layout(()), records).unwrap();
    assert!(clean.wait_until(Instant::now()).is_err());
    assert_eq!(store.saved(NAME).shutdown_state, ShutdownState::Running);
    resume.send(()).unwrap();
    pending.wait().unwrap();
    drop(writer);
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Clean);
    assert!(saved.layout.unwrap().panes[0].data.resume.is_none());
}
