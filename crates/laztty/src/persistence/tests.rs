mod candidates;
mod retention;
mod shutdown;

use super::model::{Claim, PaneData};
use super::*;
use laztty_session::{Multiplexer, MuxSnapshot};
use std::os::windows::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) const NAME: &str = "editor/../日本語";
const CHILD: &str = "LAZTTY_STORE_TEST_DIR";
const TEST: &str = "persistence::tests::crash_writer";
const RECORD: &str = "00112233445566778899aabbccddeeff";

pub(crate) fn layout<T>(data: T) -> MuxSnapshot<T> {
    let mux = Multiplexer::new((), (80, 24), PathBuf::from("C:/work"), "not-saved".into());
    let id = mux.active_id();
    let mut value = Some(data);
    mux.snapshot((mux.tab_for_pane(id).unwrap(), id), |_, _| {
        value.take().unwrap()
    })
}

pub(crate) fn sample() -> Workspace {
    Workspace {
        schema_version: 1,
        workspace_id: "a".repeat(32),
        name: NAME.into(),
        owner_sid: "S-1-5-21-42".into(),
        build_id: "test".into(),
        saved_generation: 1,
        last_run_epoch: 1,
        shutdown_state: ShutdownState::Running,
        layout: Some(layout(PaneData::default())),
    }
}

pub(crate) fn start(store: &Store) -> Lease {
    let mut lease = store.reserve(NAME).unwrap();
    let mut next = lease.state.clone();
    next.layout = Some(layout(PaneData {
        resume: Some(Resume {
            record_id: RECORD.into(),
            confirm: true,
            argv: vec!["editor.exe".into(), "dummy".into()],
            cwd: None,
            cwd_source: CwdSource::Default,
            owner_kind: OwnerKind::Root,
            reported_at: 1,
            exit_state: ExitState::Running,
            verification_summary: VerificationSummary {
                image: "C:/editor.exe".into(),
                relationship: Relationship::Root,
            },
        }),
        ..Default::default()
    }));
    lease.commit(next).unwrap();
    lease
}

fn claim(state: &Workspace) -> Claim {
    Claim {
        workspace_id: state.workspace_id.clone(),
        run_epoch: state.last_run_epoch,
        pane_id: 0,
        pane_epoch: 1,
        record_id: RECORD.into(),
        expected_revision: state.saved_generation,
    }
}

#[test]
fn different_build_recovers_directly_and_retries_after_owner_write_failure() {
    let root = tempfile::tempdir().unwrap();
    let old = Store::isolated(root.path().join("v1")).unwrap();
    let lease = start(&old);
    let dir = lease.dir.clone();
    let saved = lease.state.clone();
    drop(lease);
    mark_departed(&old, &dir);

    let mut newer = Store::isolated(root.path().join("v1")).unwrap();
    newer.owner.build = "newer-build".into();
    let listed = newer.list_saved().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].target.name, NAME);
    assert_eq!(listed[0].reason, "unclean shutdown");

    // Simulate owner.json failing to update twice in a row after the cross-build
    // epoch commit. The second failure must not advance the generation again and
    // orphan the prior build reference.
    let owner = dir.join("owner.json");
    let blocker = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&owner)
        .unwrap();
    let err = newer
        .recover(NAME, &saved.workspace_id, saved.saved_generation)
        .err()
        .unwrap();
    assert!(err.to_string().contains("epoch committed"), "{err:#}");
    let err = newer
        .recover(NAME, &saved.workspace_id, saved.saved_generation + 1)
        .err()
        .unwrap();
    assert!(err.to_string().contains("owner update failed"), "{err:#}");
    assert_eq!(
        disk::read(&dir).unwrap().saved_generation,
        saved.saved_generation + 1
    );
    drop(blocker);

    let recovered = newer
        .recover(NAME, &saved.workspace_id, saved.saved_generation + 1)
        .unwrap();
    assert_eq!(recovered.state.build_id, "newer-build");
    assert_eq!(recovered.state.last_run_epoch, saved.last_run_epoch + 2);
    assert_eq!(read_owner(&dir).unwrap().build, "newer-build");
}

#[test]
fn claim_returns_data_only_after_index_replacement_and_layout_cannot_restore_it() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::isolated(tmp.path().join("v1")).unwrap();
    let mut lease = start(&store);
    let dir = lease.dir.clone();
    let request = claim(&lease.state);
    let blocker = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(dir.join("index.json"))
        .unwrap();
    assert!(lease.claim(request.clone()).is_err());
    assert_eq!(disk::read(&dir).unwrap(), lease.state);
    drop(blocker);
    assert_eq!(lease.claim(request.clone()).unwrap().record_id, RECORD);
    assert!(lease.claim(request).is_err());
    let writer = Writer::start(lease).unwrap();
    writer.save(Some(layout(())), true).unwrap().wait().unwrap();
    let after = disk::read(&dir).unwrap();
    assert_eq!(after.saved_generation, 3);
    let data = &after.layout.as_ref().unwrap().panes[0].data;
    assert!(data.resume.is_none());
    assert_eq!(data.last_attempt.as_ref().unwrap().record_id, RECORD);
    writer.save(None, true).unwrap().wait().unwrap();
    assert_eq!(
        store
            .recover(NAME, &after.workspace_id, 4)
            .err()
            .unwrap()
            .to_string(),
        "workspace was deleted"
    );
}

#[test]
fn startup_is_exclusive_and_dropping_an_unpublished_reservation_does_not_bind_the_name() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::isolated(tmp.path().join("v1")).unwrap();
    let first = store.reserve(NAME).unwrap();
    assert!(store.reserve(NAME).is_err());
    assert!(store.reserve("different").is_ok());
    drop(first);
    assert!(store.lookup(NAME).unwrap().is_none());
    let lease = start(&store);
    let state = &lease.state;
    assert_eq!(store.lookup(NAME).unwrap().unwrap(), lease.dir);
    assert!(store.recover(NAME, &state.workspace_id, 1).is_err());
    let id = state.workspace_id.clone();
    drop(lease);
    // Losing the OS lock while its recorded owner is alive is ambiguous.
    assert!(
        store
            .recover(NAME, &id, 1)
            .err()
            .unwrap()
            .to_string()
            .contains("owner still running")
    );
    assert!(store.create(NAME).is_err());
    disk::atomic_write(&store.pointer(NAME), b"../escape").unwrap();
    assert!(store.create(NAME).is_err());
}

// Child stops at an explicit, observed boundary. The parent kills it without
// running destructors, then tries the same operation from a fresh owner.
#[test]
fn crash_writer() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let root = PathBuf::from(path);
    let store = Store::isolated(root.join("v1")).unwrap();
    let mut lease = start(&store);
    if std::env::var_os("LAZTTY_STORE_TEST_CLAIM").is_some() {
        lease.claim(claim(&lease.state)).unwrap();
    } else {
        let mut clean = lease.state.clone();
        clean.shutdown_state = ShutdownState::Clean;
        lease.commit(clean).unwrap();
    }
    std::fs::write(root.join("ready"), b"ready").unwrap();
    std::thread::park_timeout(Duration::from_secs(60));
}

#[test]
fn kill_before_and_after_claim_preserves_exactly_the_committed_state() {
    for claimed in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST])
            .env(CHILD, root.path())
            .stdout(Stdio::null())
            .env_remove("LAZTTY_STORE_TEST_CLAIM");
        if claimed {
            command.env("LAZTTY_STORE_TEST_CLAIM", "1");
        }
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut guard = Child(command.spawn().unwrap());
        let child = &mut guard.0;
        let deadline = Instant::now() + Duration::from_secs(15);
        while !root.path().join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "writer failed before commit"
            );
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("writer did not reach the commit boundary");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let store = Store::isolated(root.path().join("v1")).unwrap();
        let dir = store.lookup(NAME).unwrap().unwrap();
        let saved = disk::read(&dir).unwrap();
        let id = &saved.workspace_id;
        let generation = saved.saved_generation;
        assert!(store.recover(NAME, id, generation).is_err());
        assert!(store.list_saved().unwrap().is_empty());
        child.kill().unwrap();
        child.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while acquire(&dir).is_err() {
            assert!(Instant::now() < deadline, "OS lock was not released");
            std::thread::sleep(Duration::from_millis(10));
        }
        let listed = store.list_saved().unwrap();
        assert_eq!(listed.len(), 1);
        let entry = &listed[0];
        assert_eq!(entry.target.name, NAME);
        assert_eq!(entry.target.id, *id);
        assert_eq!(entry.target.generation, generation);
        assert_eq!(
            entry.saved_at_unix_ms,
            disk::saved_at_unix_ms(&dir).unwrap()
        );
        assert_eq!(
            entry.reason,
            if claimed {
                "unclean shutdown"
            } else {
                "clean shutdown"
            }
        );
        assert_eq!(
            store
                .recover(NAME, id, generation + 1)
                .err()
                .unwrap()
                .to_string(),
            "stale recovery request"
        );
        assert_eq!(
            store
                .recover(NAME, &"0".repeat(32), generation)
                .err()
                .unwrap()
                .to_string(),
            "stale recovery request"
        );
        let mut other = Store::isolated(root.path().join("v1")).unwrap();
        other.owner.build = "other".into();
        assert_eq!(other.list_saved().unwrap()[0].target, entry.target);
        assert_eq!(other.list_saved().unwrap()[0].reason, entry.reason);
        assert_eq!(store.saved(NAME), saved);
        let owner = dir.join("owner.json");
        let original = std::fs::read(&owner).unwrap();
        disk::atomic_write(&owner, &serde_json::to_vec(&other.owner).unwrap()).unwrap();
        assert!(store.list_saved().unwrap().is_empty());
        assert_eq!(
            store
                .recover(NAME, id, generation)
                .err()
                .unwrap()
                .to_string(),
            "inconsistent workspace owner"
        );
        disk::atomic_write(&owner, &original).unwrap();
        let blocker = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(dir.join("index.json"))
            .unwrap();
        let err = store.recover(NAME, id, generation).err().unwrap();
        assert!(err.to_string().contains("index.json"), "{err:#}");
        assert_eq!(std::fs::read(&owner).unwrap(), original);
        drop(blocker);
        assert_eq!(disk::read(&dir).unwrap(), saved);
        let blocker = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&owner)
            .unwrap();
        let err = store.recover(NAME, id, generation).err().unwrap();
        assert!(err.to_string().contains("epoch committed"), "{err:#}");
        assert_eq!(std::fs::read(&owner).unwrap(), original);
        drop(blocker);
        assert_eq!(disk::read(&dir).unwrap().saved_generation, generation + 1);
        assert!(store.discard(&entry.target).is_err());
        assert!(store.recover_session(&entry.target).is_err());
        let mut next = store.recover(NAME, id, generation + 1).unwrap();
        assert_eq!(next.state.last_run_epoch, 3);
        assert_eq!(next.state.saved_generation, generation + 2);
        assert_eq!(next.claim(claim(&next.state)).is_ok(), !claimed);
        assert!(next.claim(claim(&next.state)).is_err());
        assert!(
            disk::read(&dir).unwrap().layout.unwrap().panes[0]
                .data
                .resume
                .is_none()
        );
    }
}

#[test]
fn failed_name_publication_keeps_the_committed_generation_for_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::isolated(tmp.path().join("v1")).unwrap();
    let mut lease = store.reserve(NAME).unwrap();
    let path = store.pointer(NAME);
    std::fs::create_dir(&path).unwrap();
    let mut next = lease.state.clone();
    next.layout = Some(layout(PaneData::default()));
    assert!(lease.commit(next.clone()).is_err());
    assert_eq!(lease.state.saved_generation, 1);
    assert_eq!(disk::read(&lease.dir).unwrap(), lease.state);
    std::fs::remove_dir(path).unwrap();
    lease.commit(next).unwrap();
    assert_eq!(store.saved(NAME).saved_generation, 2);
}

#[test]
fn retired_ids_cannot_be_reintroduced_by_a_stale_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::isolated(tmp.path().join("v1")).unwrap();
    let writer = store.create(NAME).unwrap();
    let mut initial = layout(());
    initial.next_tab_id = 2;
    initial.next_pane_id = 2;
    writer
        .save(Some(initial.clone()), true)
        .unwrap()
        .wait()
        .unwrap();
    let mut tab = serde_json::to_value(&initial).unwrap();
    tab["tabs"][0]["id"] = 1.into();
    tab["last_location"][0] = 1.into();
    let mut pane = serde_json::to_value(&initial).unwrap();
    pane["tabs"][0]["layout"]["pane"] = 1.into();
    pane["tabs"][0]["active_pane"] = 1.into();
    pane["last_location"][1] = 1.into();
    pane["panes"][0]["id"] = 1.into();
    for (value, reason) in [
        (tab, "retired tab ID"),
        (pane, "retired pane ID"),
        (
            serde_json::to_value(layout(())).unwrap(),
            "IDs went backwards",
        ),
    ] {
        let next: MuxSnapshot<()> = serde_json::from_value(value).unwrap();
        next.clone().validate().unwrap();
        let err = writer.save(Some(next), true).unwrap().wait().unwrap_err();
        assert!(format!("{err:#}").contains(reason), "{err:#}");
    }
    writer.save(Some(initial), true).unwrap().wait().unwrap();
    assert_eq!(store.saved(NAME).saved_generation, 2);
}

#[test]
fn canonical_workspace_slot_rejects_a_junction_even_when_dangling() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let application = crate::app_dir::under(base).unwrap();
    let target = application.join("target");
    std::fs::create_dir(&target).unwrap();
    let output = std::process::Command::new("cmd.exe")
        .current_dir(&application)
        .args(["/d", "/c", "mklink", "/J", "workspaces", "target"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let rejected = || {
        assert!(crate::app_dir::under(base).is_err());
        assert!(!base.join("laztty-sessions").exists());
    };
    rejected();
    std::fs::remove_dir(target).unwrap();
    rejected();
}

#[test]
fn only_the_canonical_store_is_opened_and_the_old_store_is_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let old = base.join("laztty-sessions/workspaces/v1");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    let old = Store::isolated(old).unwrap();
    let old_workspace = start(&old).state;
    let open = || {
        Store::under(
            &crate::app_dir::under(base)?,
            Owner::current("test", "instance", "endpoint").unwrap(),
        )
    };
    let store = open().unwrap();
    assert_eq!(store.root, base.join("laztty/workspaces/v1"));
    assert!(store.lookup(NAME).unwrap().is_none());
    let workspace = start(&store).state;
    assert_ne!(workspace.workspace_id, old_workspace.workspace_id);
    assert_eq!(open().unwrap().saved(NAME), workspace);
    assert_eq!(old.saved(NAME), old_workspace);
}

#[test]
fn an_unusable_canonical_root_never_selects_an_alternate_store() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    std::fs::write(base.join("laztty"), b"unchanged").unwrap();
    let other = base.join("laztty-sessions");
    ensure_private_directory(&other).unwrap();
    let message = crate::app_dir::under(base).unwrap_err().to_string();
    for part in [
        base.join("laztty").to_string_lossy().as_ref(),
        "cannot be used safely:",
        "rename this folder",
    ] {
        assert!(message.contains(part), "{message}");
    }
    assert!(other.read_dir().unwrap().next().is_none());
    assert_eq!(std::fs::read(base.join("laztty")).unwrap(), b"unchanged");
}

#[test]
fn administrators_owned_parent_keeps_private_workspace_children_user_owned() -> Result<()> {
    use laztty_win_ipc::security::test_support::{
        create_administrators_owned_directory, directory_owner_sid,
    };
    let temp = tempfile::tempdir()?;
    let parent = temp.path().join("laztty");
    if !create_administrators_owned_directory(&parent)? {
        return Ok(());
    }
    let application = crate::app_dir::under(temp.path())?;
    let store = Store::under(
        &application,
        Owner::current("test", "instance", "endpoint")?,
    )?;
    assert_eq!(directory_owner_sid(&parent)?, "S-1-5-32-544");
    for path in [application.join("workspaces"), store.root] {
        verify_private_directory(&path)?;
        assert_eq!(directory_owner_sid(&path)?, current_user_sid()?);
    }
    Ok(())
}

#[test]
fn application_directory_accepts_a_shared_parent_but_rechecks_private_children() {
    let tmp = tempfile::tempdir().unwrap();
    let open = || {
        Store::under(
            &crate::app_dir::under(tmp.path())?,
            Owner::current("test", "instance", "endpoint").unwrap(),
        )
    };
    let store = open().unwrap();
    assert_eq!(open().unwrap().root, store.root);
    assert!(
        store
            .recover(NAME, RECORD, 1)
            .err()
            .unwrap()
            .to_string()
            .contains("no saved workspace")
    );
    std::fs::remove_file(store.pointer(NAME).with_extension("lock")).unwrap();
    std::fs::remove_file(store.root.join("maintenance.lock")).unwrap();
    std::fs::remove_dir(&store.root).unwrap();
    std::fs::write(&store.root, b"conflict").unwrap();
    assert!(open().is_err());
    assert_eq!(std::fs::read(&store.root).unwrap(), b"conflict");
}

#[test]
fn neither_clean_nor_damaged_workspaces_are_silently_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::isolated(tmp.path().join("v1")).unwrap();
    let mut lease = start(&store);
    let mut clean = lease.state.clone();
    clean.shutdown_state = ShutdownState::Clean;
    lease.commit(clean).unwrap();
    let clean = lease.state.clone();
    assert_eq!(clean.saved_generation, 2);
    drop(lease);
    let error = store.reserve(NAME).err().unwrap().to_string();
    assert!(error.contains("recover or discard"));
    assert!(error.contains("laztty session recover NAME --discard"));
    assert!(!error.contains(NAME));
    assert_eq!(store.saved(NAME), clean);
    let path = store.index_path(NAME);
    std::fs::write(&path, b"corrupt").unwrap();
    assert!(store.reserve(NAME).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"corrupt");
}

#[test]
fn name_and_owner_must_match_the_workspace_even_for_a_valid_pointer() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::isolated(tmp.path().join("v1")).unwrap();
    let lease = start(&store);
    let id = lease.state.workspace_id.clone();
    drop(lease);
    disk::atomic_write(&store.pointer("alias"), id.as_bytes()).unwrap();
    let mismatch = |store: &Store, name: &str| {
        assert_eq!(
            store.recover(name, &id, 1).err().unwrap().to_string(),
            "workspace identity mismatch"
        );
    };
    mismatch(&store, "alias");
    store.sid = "S-1-0-0".into();
    mismatch(&store, NAME);
}

#[test]
fn missing_workspace_directory_is_never_recreated_during_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::isolated(tmp.path().join("v1")).unwrap();
    let lease = start(&store);
    let dir = lease.dir.clone();
    drop(lease);
    std::fs::rename(&dir, store.root.join("unavailable")).unwrap();
    assert!(store.lookup(NAME).is_err());
    assert!(!dir.exists());
}

fn released_candidate(store: &Store) -> crate::session_wire::RecoveryTarget {
    let lease = start(store);
    mark_departed(store, &lease.dir);
    drop(lease);
    let mut entries = store.list_saved().unwrap();
    assert_eq!(entries.len(), 1);
    entries.remove(0).target
}

pub(crate) fn block_index(store: &Store) -> File {
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(store.index_path(NAME))
        .unwrap()
}

// Simulate a previous owner whose PID has been reused by this test process.
pub(crate) fn mark_departed(store: &Store, dir: &Path) {
    let mut old = serde_json::to_value(&store.owner).unwrap();
    old["created"] = serde_json::json!(1);
    disk::atomic_write(&dir.join("owner.json"), &serde_json::to_vec(&old).unwrap()).unwrap();
}

#[test]
fn discard_requires_the_exact_selected_generation_and_identity() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let first = released_candidate(&store);
    let mut stale = first.clone();
    stale.generation += 1;
    assert!(store.discard(&stale).is_err());
    let reservation = lock(&store.pointer(NAME).with_extension("lock")).unwrap();
    assert!(store.list_saved().unwrap().is_empty());
    assert!(store.discard(&first).is_err());
    drop(reservation);
    let blocker = block_index(&store);
    assert!(store.discard(&first).is_err());
    drop(blocker);
    assert_eq!(store.list_saved().unwrap()[0].target, first);
    store.discard(&first).unwrap();
    assert!(store.list_saved().unwrap().is_empty());
    let deleted = store.saved(NAME);
    assert_eq!(deleted.shutdown_state, ShutdownState::Deleted);
    assert!(deleted.layout.is_none());
    let second = released_candidate(&store);
    assert_eq!(first.generation, second.generation);
    assert_ne!(first.id, second.id);
    assert!(store.discard(&first).is_err());
    assert!(store.recover_session(&first).is_err());
    assert_eq!(store.list_saved().unwrap()[0].target, second);
}

#[test]
fn only_an_unpublished_restore_can_retry_with_a_live_owner() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::isolated(root.path().join("v1")).unwrap();
    let target = released_candidate(&store);
    let original = store.saved(NAME);
    let (layout_only, writer) = store.recover_session(&target).unwrap();
    assert_eq!(
        layout_only.last_location(),
        original.layout.as_ref().unwrap().last_location
    );
    assert!(store.list_saved().unwrap().is_empty());
    let mut retry = target.clone();
    retry.generation += 1;
    assert!(store.discard(&retry).is_err());
    assert!(store.recover_session(&retry).is_err());
    drop(writer); // Setup failed before Session::save_initial.
    let mut foreign = Store::isolated(store.root.clone()).unwrap();
    foreign.owner.instance.push_str("-other");
    assert!(foreign.list_saved().unwrap().is_empty());
    assert!(foreign.recover_session(&retry).is_err());
    assert_eq!(store.list_saved().unwrap()[0].target, retry);
    assert!(store.recover_session(&target).is_err());
    let blocker = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(store.root.join(&target.id).join("owner.json"))
        .unwrap();
    assert!(store.recover_session(&retry).is_err());
    drop(blocker);
    retry.generation += 1;
    assert_eq!(store.list_saved().unwrap()[0].target, retry);
    let (_, writer) = store.recover_session(&retry).unwrap();
    let blocker = block_index(&store);
    assert!(writer.save(Some(layout(())), true).unwrap().wait().is_err());
    drop(writer);
    drop(blocker);
    retry.generation += 1;
    assert_eq!(store.list_saved().unwrap()[0].target, retry);
    let (_, mut writer) = store.recover_session(&retry).unwrap();
    let candidates = writer.take_candidates();
    writer
        .save_with_candidates(Some(layout(())), true, candidates)
        .unwrap()
        .wait()
        .unwrap();
    drop(writer);
    let saved = store.saved(NAME);
    assert_eq!(saved.layout, original.layout);
    assert_eq!(saved.last_run_epoch, original.last_run_epoch + 4);
    assert!(store.list_saved().unwrap().is_empty());
    retry.generation = saved.saved_generation;
    assert!(store.discard(&retry).is_err());
    assert!(store.recover_session(&retry).is_err());
}

#[test]
fn third_build_cannot_orphan_interrupted_cross_build_handoff() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("v1");
    let build_a = Store::open(
        dir.clone(),
        Owner::current("build-a", "inst-a", "pipe-a").unwrap(),
    )
    .unwrap();
    let build_b = Store::open(
        dir.clone(),
        Owner::current("build-b", "inst-b", "pipe-b").unwrap(),
    )
    .unwrap();
    let build_c = Store::open(dir, Owner::current("build-c", "inst-c", "pipe-c").unwrap()).unwrap();

    let target = released_candidate(&build_a);
    let owner_path = build_a.root.join(&target.id).join("owner.json");
    let blocker = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&owner_path)
        .unwrap();
    // Build B commits epoch+1 with build_id=B, then fails to replace owner.json (still A).
    assert!(build_b.recover_session(&target).is_err());
    drop(blocker);

    let interrupted = build_c.list_saved().unwrap()[0].target.clone();
    assert_eq!(interrupted.generation, target.generation + 1);
    // Build C must reject advancing the epoch while B's handoff is incomplete,
    // preserving the workspace so B can retry (or C can explicitly discard it).
    let err = build_c
        .recover_session(&interrupted)
        .err()
        .expect("third build must be rejected");
    assert!(
        format!("{err:#}").contains("interrupted cross-build restore"),
        "{err:#}"
    );
    assert_eq!(build_b.list_saved().unwrap()[0].target, interrupted);

    let (_, writer) = build_b.recover_session(&interrupted).unwrap();
    drop(writer);
    let after_b = build_b.saved(NAME);
    assert_eq!(after_b.build_id, "build-b");
    assert_eq!(
        read_owner(&build_b.root.join(&target.id)).unwrap().build,
        "build-b"
    );
}
