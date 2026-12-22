use super::super::tests::sample;
use super::*;
use laztty_win_ipc::security::create_private_directory;
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

fn isolated() -> (TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("workspace");
    create_private_directory(&dir).unwrap();
    (root, dir)
}

fn index(dir: &Path) -> Index {
    serde_json::from_slice(&fs::read(dir.join(INDEX)).unwrap()).unwrap()
}

#[test]
fn failed_index_replacement_keeps_both_generations_until_retry_commits() {
    let (_root, dir) = isolated();
    let mut state = sample();
    commit(&dir, &state).unwrap();
    let first = index(&dir).current.path(&dir).unwrap();
    state.saved_generation += 1;
    commit(&dir, &state).unwrap();
    let second = index(&dir).current.path(&dir).unwrap();
    assert_eq!(index(&dir).previous.unwrap().path(&dir).unwrap(), first);

    // Allow validation and the generation write but not the final rename.
    let prevent_delete = |path: &Path| {
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .unwrap()
    };
    let reader = prevent_delete(&dir.join(INDEX));
    let previous = state.clone();
    state.saved_generation += 1;
    let error = commit(&dir, &state).unwrap_err();
    assert!(error.to_string().contains("replace"), "{error:#}");
    drop(reader);
    assert_eq!(read(&dir).unwrap(), previous);
    // A crash after writing a generation can still leave an orphan.
    let orphan = Generation::create(&dir, &state)
        .unwrap()
        .path(&dir)
        .unwrap();
    let orphan_bytes = fs::read(&orphan).unwrap();
    state.last_run_epoch += 1;
    // Failure to clean up an obsolete generation must not undo publication.
    let _busy = prevent_delete(&first);
    commit(&dir, &state).unwrap();
    assert_eq!(read(&dir).unwrap(), state);
    assert_eq!(fs::read(&orphan).unwrap(), orphan_bytes);
    assert_eq!(index(&dir).previous.unwrap().path(&dir).unwrap(), second);
    assert!(first.exists());
}

#[test]
fn live_observer_excludes_rotation_but_propagates_stable_damage() {
    use super::super::{Store, tests::start};

    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let mut lease = start(&store);
    let name = lease.state.name.clone();
    lease.commit(lease.state.clone()).unwrap();
    let previous = |dir: &Path| index(dir).previous.unwrap().path(dir).unwrap();
    let old = previous(&lease.dir);
    let saved = store
        .observe(&name, |dir| {
            let bytes = read_bytes(&dir.join(INDEX), INDEX_LIMIT)?;
            // Cleanup during load could remove the previous generation
            // before open or leave its open handle with zero links.
            assert!(matches!(
                lease.observation.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            load(dir, &bytes).map(|(_, state, _)| state)
        })
        .unwrap();
    assert_eq!(saved, lease.state);
    lease.commit(saved).unwrap();
    assert!(!old.exists());
    assert_eq!(store.saved(&name), lease.state);

    let failure = || {
        let error = store.observe(&name, read).unwrap_err();
        error.downcast_ref::<io::Error>().unwrap().kind()
    };
    let path = previous(&lease.dir);
    fs::hard_link(&path, lease.dir.join("alias")).unwrap();
    assert_eq!(failure(), io::ErrorKind::PermissionDenied);
    fs::remove_file(path).unwrap();
    assert_eq!(failure(), io::ErrorKind::NotFound);
}

#[test]
fn damaged_current_never_falls_back_or_allows_reinitialization() {
    let (_root, dir) = isolated();
    let initial = sample();
    commit(&dir, &initial).unwrap();
    let mut state = initial.clone();
    state.saved_generation += 1;
    commit(&dir, &state).unwrap();
    let saved_index = fs::read(dir.join(INDEX)).unwrap();
    let current = index(&dir).current.path(&dir).unwrap();
    state.last_run_epoch += 1;
    let altered = serde_json::to_vec(&state).unwrap();
    fs::write(&current, &altered).unwrap();
    assert!(format!("{:#}", read(&dir).unwrap_err()).contains("checksum"));
    state.saved_generation += 1;
    assert!(commit(&dir, &state).is_err());
    assert_eq!(fs::read(&current).unwrap(), altered);
    fs::remove_file(&current).unwrap();
    for error in [read(&dir).unwrap_err(), commit(&dir, &initial).unwrap_err()] {
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::NotFound
        );
    }
    assert_eq!(fs::read(dir.join(INDEX)).unwrap(), saved_index);
}

#[test]
fn unsupported_or_malformed_indexes_do_not_select_or_delete_any_generation() {
    let (_root, dir) = isolated();
    let state = sample();
    commit(&dir, &state).unwrap();
    let mut saved = index(&dir);
    let path = saved.current.path(&dir).unwrap();
    let bytes = fs::read(&path).unwrap();
    saved.schema_version += 1;
    for invalid in [
        serde_json::to_vec(&saved).unwrap(),
        b"{".to_vec(),
        vec![0; INDEX_LIMIT + 1],
    ] {
        fs::write(dir.join(INDEX), &invalid).unwrap();
        assert!(read(&dir).is_err());
        assert!(commit(&dir, &state).is_err());
        assert_eq!(fs::read(dir.join(INDEX)).unwrap(), invalid);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::remove_file(dir.join(INDEX)).unwrap();
    assert!(read(&dir).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn generation_and_identity_must_follow_the_committed_workspace() {
    let (_root, dir) = isolated();
    let initial = sample();
    let mut next = initial.clone();
    next.saved_generation += 1;
    assert!(commit(&dir, &next).is_err());
    commit(&dir, &initial).unwrap();
    assert!(commit(&dir, &initial).is_err());
    let mut skipped = next.clone();
    skipped.saved_generation += 1;
    let mut renamed = next.clone();
    renamed.name.push('x');
    let mut other_owner = next.clone();
    other_owner.owner_sid.push('1');
    let mut other_id = next.clone();
    other_id.workspace_id = if initial.workspace_id == "0".repeat(32) {
        "1"
    } else {
        "0"
    }
    .repeat(32);
    let mut other_build = next.clone();
    other_build.build_id.push('x');
    let mut other_build_clean = next.clone();
    other_build_clean.build_id.push('x');
    other_build_clean.last_run_epoch += 1;
    other_build_clean.shutdown_state = ShutdownState::Clean;
    let mut other_build_deleted = next.clone();
    other_build_deleted.build_id.push('x');
    other_build_deleted.last_run_epoch += 1;
    other_build_deleted.shutdown_state = ShutdownState::Deleted;
    let mut jumped = next.clone();
    jumped.last_run_epoch += 2;
    for invalid in [
        skipped,
        renamed,
        other_owner,
        other_id,
        other_build,
        other_build_clean,
        other_build_deleted,
        jumped,
    ] {
        assert!(commit(&dir, &invalid).is_err());
        assert_eq!(read(&dir).unwrap(), initial);
    }
    commit(&dir, &next).unwrap();
    let mut handoff = next.clone();
    handoff.saved_generation += 1;
    handoff.last_run_epoch += 1;
    handoff.build_id.push('x');
    handoff.shutdown_state = ShutdownState::Running;
    commit(&dir, &handoff).unwrap();
    assert_eq!(read(&dir).unwrap(), handoff);
}

#[test]
fn checked_read_preserves_not_found_and_enforces_the_exact_limit() {
    let (_root, dir) = isolated();
    let path = dir.join("pointer");
    let error = read_bytes(&path, 3).unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::NotFound
    );
    atomic_write(&path, b"123").unwrap();
    assert_eq!(read_bytes(&path, 3).unwrap(), b"123");
    assert!(read_bytes(&path, 2).is_err());
}

#[test]
fn matching_checksum_cannot_bypass_canonical_workspace_validation() {
    let (_root, dir) = isolated();
    let state = sample();
    commit(&dir, &state).unwrap();
    let mut saved = index(&dir);
    let path = saved.current.path(&dir).unwrap();
    let bytes = serde_json::to_vec_pretty(&state).unwrap();
    fs::write(&path, &bytes).unwrap();
    saved.current.sha256 = checksum(&bytes);
    atomic_write(&dir.join(INDEX), &serde_json::to_vec(&saved).unwrap()).unwrap();
    assert!(format!("{:#}", read(&dir).unwrap_err()).contains("non-canonical"));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn unreadable_previous_generation_blocks_rotation_and_preserves_originals() {
    let (_root, dir) = isolated();
    let mut state = sample();
    commit(&dir, &state).unwrap();
    state.saved_generation += 1;
    commit(&dir, &state).unwrap();
    let saved = index(&dir);
    let previous = saved.previous.unwrap().path(&dir).unwrap();
    let current = saved.current.path(&dir).unwrap();
    fs::write(&previous, b"broken").unwrap();
    state.saved_generation += 1;
    assert!(commit(&dir, &state).is_err());
    assert!(read(&dir).is_err());
    assert_eq!(fs::read(&previous).unwrap(), b"broken");
    fs::remove_file(previous).unwrap();
    assert!(commit(&dir, &sample()).is_err());
    assert!(read(&dir).is_err());
    assert_eq!(index(&dir).current.path(&dir).unwrap(), current);
    assert_eq!(checksum(&fs::read(current).unwrap()), saved.current.sha256);
}

#[test]
fn exact_workspace_byte_limit_round_trips_and_overflow_cannot_replace_it() {
    let (_root, dir) = isolated();
    let mut state = sample();
    let padding = WORKSPACE_LIMIT - serde_json::to_vec(&state).unwrap().len();
    state.build_id.push_str(&"a".repeat(padding));
    commit(&dir, &state).unwrap();
    let saved = read(&dir).unwrap();
    assert_eq!(serde_json::to_vec(&saved).unwrap().len(), WORKSPACE_LIMIT);
    state.saved_generation += 1;
    state.layout.as_mut().unwrap().next_pane_id = 10;
    assert!(
        commit(&dir, &state)
            .unwrap_err()
            .to_string()
            .contains("exceeds")
    );
    assert!(read(&dir).unwrap() == saved);
}

proptest::proptest! {
    #[test]
    fn split_ratio_is_stable_in_canonical_json(ratio in 0.05_f32..=0.95_f32) {
        let mut state = sample();
        let layout = state.layout.as_mut().unwrap();
        let mut second = layout.panes[0].clone();
        second.id = layout.next_pane_id;
        layout.next_pane_id += 1;
        layout.tabs[0].layout = serde_json::from_value(serde_json::json!({
            "kind":"split", "orientation":"vertical", "ratio":ratio,
            "a":{"kind":"leaf","pane":layout.panes[0].id},
            "b":{"kind":"leaf","pane":second.id}
        })).unwrap();
        layout.panes.push(second);
        state.validate().unwrap();
        let bytes = serde_json::to_vec(&state).unwrap();
        let decoded: Workspace = serde_json::from_slice(&bytes).unwrap();
        proptest::prop_assert_eq!(&decoded, &state);
        proptest::prop_assert_eq!(serde_json::to_vec(&decoded).unwrap(), bytes);
    }
}

const CHILD_INDEX: &str = "LAZTTY_TEST_INTERRUPTED_INDEX";
const CHILD_PHASE: &str = "LAZTTY_TEST_INTERRUPTED_PHASE";

pub(super) fn interrupt_replacement(path: &Path, phase: &str) {
    if std::env::var_os(CHILD_INDEX).as_deref() == Some(path.as_os_str())
        && std::env::var(CHILD_PHASE).as_deref() == Ok(phase)
    {
        // Exit without unwinding or dropping the pending temporary file.
        std::process::exit(73);
    }
}

#[test]
fn index_replacement_is_the_commit_point() {
    let mut next = sample();
    next.saved_generation += 1;
    next.last_run_epoch += 1;
    if let Some(index) = std::env::var_os(CHILD_INDEX) {
        commit(Path::new(&index).parent().unwrap(), &next).unwrap();
        panic!("commit did not reach the selected interruption point");
    }

    for phase in ["before", "after"] {
        let (_root, dir) = isolated();
        let initial = sample();
        commit(&dir, &initial).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "persistence::disk::tests::index_replacement_is_the_commit_point",
            ])
            .env(CHILD_INDEX, dir.join(INDEX))
            .env(CHILD_PHASE, phase)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        let recovered = read(&dir).unwrap();
        assert_eq!(&recovered, if phase == "before" { &initial } else { &next });
    }
}

#[test]
fn refuses_epoch_rollback_resurrection_and_missing_history() {
    let (_root, dir) = isolated();
    let mut state = sample();
    state.last_run_epoch = 2;
    commit(&dir, &state).unwrap();
    state.saved_generation += 1;
    state.last_run_epoch = 1;
    assert!(commit(&dir, &state).is_err());
    state.last_run_epoch = 2;
    let mut deleted = state.clone();
    deleted.shutdown_state = ShutdownState::Deleted;
    deleted.layout = None;
    commit(&dir, &deleted).unwrap();
    state.saved_generation += 1;
    assert!(commit(&dir, &state).is_err());
    let mut bad = index(&dir);
    bad.previous = None;
    assert!(load(&dir, &serde_json::to_vec(&bad).unwrap()).is_err());
    bad.current.suffix = "../bad".into();
    assert!(bad.current.path(&dir).is_err());
    bad.current.suffix = "/".repeat(RANDOM_CHARS);
    assert!(bad.current.path(&dir).is_err());
    let mut bad = index(&dir);
    let source = bad.current.path(&dir).unwrap();
    bad.current.number += 1;
    atomic_write(&bad.current.path(&dir).unwrap(), &fs::read(source).unwrap()).unwrap();
    assert!(format!("{:#}", bad.current.load(&dir).unwrap_err()).contains("generation mismatch"));
}

#[test]
fn ordinary_reader_allows_rotation_and_obsolete_generation_is_removed() {
    let (_root, dir) = isolated();
    let mut state = sample();
    commit(&dir, &state).unwrap();
    let obsolete = index(&dir).current.path(&dir).unwrap();
    let reader = File::open(dir.join(INDEX)).unwrap();
    state.saved_generation += 1;
    let result = commit(&dir, &state);
    drop(reader);
    if let Err(error) = result {
        assert!(should_retry(&error), "{error:#}");
        commit(&dir, &state).unwrap();
    }
    state.saved_generation += 1;
    commit(&dir, &state).unwrap();
    assert_eq!(read(&dir).unwrap(), state);
    assert!(!obsolete.exists());
}

#[test]
fn replacement_refuses_a_linked_target_without_changing_either_name() {
    let (_root, dir) = isolated();
    let path = dir.join("name.id");
    let alias = dir.join("alias");
    atomic_write(&path, b"before").unwrap();
    fs::hard_link(&path, &alias).unwrap();
    assert!(atomic_write(&path, b"after").is_err());
    assert_eq!(fs::read(path).unwrap(), b"before");
    assert_eq!(fs::read(alias).unwrap(), b"before");
}

#[test]
fn ordinary_permission_and_data_errors_are_not_persistent_retry_conditions() {
    let system_error =
        |code| anyhow::Error::new(io::Error::from_raw_os_error(code as i32)).context("read");
    assert!(should_retry(&system_error(ERROR_SHARING_VIOLATION)));
    assert!(!should_retry(&system_error(ERROR_ACCESS_DENIED)));
    assert!(!should_retry(&anyhow::Error::new(io::Error::from(
        io::ErrorKind::InvalidData
    ))));
    let blocked =
        system_error(ERROR_ACCESS_DENIED).context(BlockedReplacement("index.json".into()));
    assert!(should_retry(&blocked));
}
