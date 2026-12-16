use super::*;
use std::time::UNIX_EPOCH;

const DAY: u64 = 86_400_000;
const OBSERVED: u64 = 1_800_000_000_000;

fn date(store: &Store, name: &str, days_ago: u64) {
    File::options()
        .write(true)
        .open(store.index_path(name))
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_millis(OBSERVED - days_ago * DAY))
        .unwrap();
}

fn stopped(store: &Store, name: &str, days_ago: u64) -> PathBuf {
    let writer = store.create_auto(name).unwrap();
    writer.save(Some(layout(())), true).unwrap().wait().unwrap();
    writer
        .shutdown(layout(()), Candidates::new())
        .unwrap()
        .wait()
        .unwrap();
    drop(writer);
    let dir = store.lookup(name).unwrap().unwrap();
    mark_departed(store, &dir);
    date(store, name, days_ago);
    dir
}

fn latest_ten(store: &Store) {
    for day in 1..=10 {
        stopped(store, &format!("recent-{day}"), day);
    }
}

#[test]
fn keeps_latest_ten_across_builds_and_reclaims_old_files_only_after_grace() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let old = Store::open(
        store.root.clone(),
        Owner::current("old", "old", "old").unwrap(),
    )
    .unwrap();
    latest_ten(&store);
    let dir = stopped(&old, "a", 100);
    let pointer = old.pointer("a");
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    assert_eq!(store.prune_at(OBSERVED + 30 * DAY - 1).unwrap(), 0);
    assert!(store.saved_builds().unwrap().contains("old"));
    assert_eq!(store.prune_at(OBSERVED + 30 * DAY).unwrap(), 1);
    assert!(!store.saved_builds().unwrap().contains("old"));
    assert!(!pointer.exists() && !pointer.with_extension("lock").exists());
    assert!(!dir.exists());
    assert_eq!(store.list_saved().unwrap().len(), 10);
    assert_eq!(store.prune_at(OBSERVED + 120 * DAY).unwrap(), 0);
}

#[test]
fn a_restore_restarts_grace_and_unrelated_files_are_never_removed() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    latest_ten(&store);
    let dir = stopped(&store, "restored", 80);
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    let state = store.saved("restored");
    let lease = store
        .recover("restored", &state.workspace_id, state.saved_generation)
        .unwrap();
    mark_departed(&store, &dir);
    let later = OBSERVED + 40 * DAY;
    assert_eq!(store.prune_at(later).unwrap(), 0);
    drop(lease);
    date(&store, "restored", 20);
    assert_eq!(store.prune_at(later).unwrap(), 0);
    assert_eq!(store.prune_at(later + 29 * DAY).unwrap(), 0);
    let unknown = dir.join("unrelated");
    std::fs::write(&unknown, b"keep").unwrap();
    assert_eq!(store.prune_at(later + 30 * DAY).unwrap(), 1);
    assert!(store.lookup("restored").unwrap().is_none());
    assert_eq!(std::fs::read(unknown).unwrap(), b"keep");
}

#[test]
fn only_verified_stopped_automatic_workspaces_participate_in_ranking() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    latest_ten(&store);
    let explicit = "session-test-123";
    let writer = store.create(explicit).unwrap();
    writer.save(Some(layout(())), true).unwrap().wait().unwrap();
    drop(writer);
    mark_departed(&store, &store.lookup(explicit).unwrap().unwrap());
    let legacy = stopped(&store, "session-test-124", 90);
    std::fs::remove_file(legacy.join("automatic.json")).unwrap();
    let broken = stopped(&store, "broken", 90);
    disk::atomic_write(&broken.join("index.json"), b"broken").unwrap();
    let invalid = stopped(&store, "invalid", 90);
    let invalid_marker = serde_json::json!({
        "workspace_id": store.saved("invalid").workspace_id,
        "generation": store.saved("invalid").saved_generation,
        "observed_ms": 0,
    });
    disk::atomic_write(
        &invalid.join("automatic.json"),
        &serde_json::to_vec(&invalid_marker).unwrap(),
    )
    .unwrap();
    let alive = stopped(&store, "alive", 90);
    disk::atomic_write(
        &alive.join("owner.json"),
        &serde_json::to_vec(&store.owner).unwrap(),
    )
    .unwrap();
    let unknown = stopped(&store, "unknown", 90);
    disk::atomic_write(&unknown.join("owner.json"), b"{}").unwrap();
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    assert_eq!(store.prune_at(OBSERVED + 60 * DAY).unwrap(), 0);
    assert_eq!(store.list_saved().unwrap().len(), 13);
    for name in [
        explicit,
        "session-test-124",
        "broken",
        "invalid",
        "alive",
        "unknown",
    ] {
        assert!(store.index_path(name).is_file());
    }
}

#[test]
fn confirmed_deletion_of_an_automatic_workspace_needs_no_grace_or_quota() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    for (name, writer) in [
        ("automatic", store.create_auto("automatic").unwrap()),
        ("named", store.create("named").unwrap()),
    ] {
        writer.save(Some(layout(())), true).unwrap().wait().unwrap();
        writer.save(None, true).unwrap().wait().unwrap();
        drop(writer);
        assert_eq!(store.saved(name).shutdown_state, ShutdownState::Deleted);
    }
    let dir = store.lookup("automatic").unwrap().unwrap();
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    mark_departed(&store, &dir);
    mark_departed(&store, &store.lookup("named").unwrap().unwrap());
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 1);
    assert!(!dir.exists());
    assert!(store.lookup("automatic").unwrap().is_none());
    assert_eq!(store.saved("named").shutdown_state, ShutdownState::Deleted);
}

#[test]
fn removal_rechecks_the_owner_timestamp_and_generation_after_collection() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let dir = stopped(&store, NAME, 80);
    let before = store.saved(NAME);

    let error = store
        .remove_after_collection(OBSERVED, || {
            disk::atomic_write(
                &dir.join("owner.json"),
                &serde_json::to_vec(&store.owner).unwrap(),
            )
            .unwrap();
        })
        .unwrap_err();
    assert!(
        error.to_string().contains("owner still running"),
        "{error:#}"
    );
    assert_eq!(store.saved(NAME), before);
    mark_departed(&store, &dir);

    let error = store
        .remove_after_collection(OBSERVED, || date(&store, NAME, 1))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "automatic workspace changed during cleanup"
    );
    assert_eq!(store.saved(NAME), before);

    let error = store
        .remove_after_collection(OBSERVED, || {
            drop(
                store
                    .recover(NAME, &before.workspace_id, before.saved_generation)
                    .unwrap(),
            );
            mark_departed(&store, &dir);
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "stale recovery request");
    let restored = store.saved(NAME);
    assert_eq!(restored.saved_generation, before.saved_generation + 1);
    assert_eq!(restored.layout, before.layout);
}

#[test]
fn removal_rejects_a_new_observation_of_the_same_generation() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let dir = stopped(&store, NAME, 80);
    let before = store.saved(NAME);
    let marker = dir.join("automatic.json");
    let unrelated = dir.join("unrelated");
    std::fs::write(&unrelated, b"keep").unwrap();
    let updated = serde_json::to_vec(&serde_json::json!({
        "workspace_id": &before.workspace_id,
        "generation": before.saved_generation,
        "observed_ms": OBSERVED + DAY,
    }))
    .unwrap();
    let error = store
        .remove_after_collection(OBSERVED, || disk::atomic_write(&marker, &updated).unwrap())
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "automatic workspace changed during cleanup"
    );
    assert_eq!(store.lookup(NAME).unwrap().unwrap(), dir);
    assert_eq!(store.saved(NAME), before);
    assert_eq!(std::fs::read(marker).unwrap(), updated);
    assert_eq!(std::fs::read(unrelated).unwrap(), b"keep");
}

#[test]
fn discovery_in_another_store_waits_for_the_workspace_under_maintenance() {
    use std::sync::mpsc::{self, RecvTimeoutError};

    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let reader = Store::isolated(store.root.clone()).unwrap();
    stopped(&store, "work", 1);
    let (started, waiting) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    std::thread::scope(|scope| {
        store
            .collect_saved(true, |lease| {
                assert_eq!(lease.state.name, "work");
                scope.spawn(|| {
                    started.send(()).unwrap();
                    finished.send(reader.list_saved()).unwrap();
                });
                waiting.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(matches!(
                    result.recv_timeout(Duration::from_millis(100)),
                    Err(RecvTimeoutError::Timeout)
                ));
                Ok(())
            })
            .unwrap();
        let entries = result
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].target.name, "work");
    });
}

#[test]
fn failed_automatic_marker_does_not_publish_or_keep_the_reservation() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let lease = store.reserve(NAME).unwrap();
    let dir = lease.dir.clone();
    let obstacle = dir.join("automatic.json");
    std::fs::create_dir(&obstacle).unwrap();
    assert!(lease.start_automatic().is_err());
    assert!(obstacle.is_dir());
    assert!(!dir.join("owner.json").exists());
    assert!(!dir.join("lease.lock").exists());
    assert!(store.lookup(NAME).unwrap().is_none());
    assert_ne!(stopped(&store, NAME, 1), dir);
}

#[test]
fn only_removing_the_pointer_commits_retirement_even_if_files_are_busy() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let dir = stopped(&store, NAME, 1);
    let target = store.list_saved().unwrap().remove(0).target;
    store.discard(&target).unwrap();
    let pointer = store.pointer(NAME);
    let registration = lock(&pointer.with_extension("lock")).unwrap();
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    assert!(lock(&pointer.with_extension("lock")).is_err());
    drop(registration);
    let block_pointer = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&pointer)
        .unwrap();
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    assert_eq!(store.saved(NAME).shutdown_state, ShutdownState::Deleted);
    drop(block_pointer);

    let block_cleanup = block_index(&store);
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 1);
    assert!(store.lookup(NAME).unwrap().is_none());
    assert!(dir.join("index.json").is_file());
    assert!(!dir.join("lease.lock").exists());
    drop(block_cleanup);
    assert_eq!(store.prune_at(OBSERVED).unwrap(), 0);
    assert_ne!(stopped(&store, NAME, 1), dir);
    assert!(dir.join("index.json").is_file());
}

#[test]
fn maintenance_timeout_precedes_any_name_lock() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let guard = store.registry_guard(true).unwrap();
    let start = Instant::now();
    let error = store.reserve(NAME).err().unwrap();
    assert_eq!(error.to_string(), "workspace registry busy");
    assert!(start.elapsed() >= Duration::from_secs(2));
    assert!(!store.pointer(NAME).with_extension("lock").exists());
    drop(guard);
    store.reserve(NAME).unwrap();
}
