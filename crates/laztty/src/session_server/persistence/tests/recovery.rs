//! Exercise the registry, server reservation and writer together.
use super::*;
use crate::{
    session_server::tests::{Harness, fixture, ready_pid},
    session_wire::{Command, DormantState, Launch, RecoveryEntry, RecoveryTarget, Reply, Request},
};
use laztty_session::PaneKind;

fn isolated() -> (tempfile::TempDir, Harness) {
    let root = tempfile::tempdir().unwrap();
    let mut h = Harness::new();
    h.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
    (root, h)
}

fn launch() -> Launch {
    let mut launch = fixture();
    launch.argv.clear();
    launch
}

fn list(h: &Harness) -> Vec<RecoveryEntry> {
    let Reply::Recoverable(entries) = h
        .server
        .recovery_request(&mut None, Request::ListRecoverable)
        .unwrap()
    else {
        panic!("expected recovery list")
    };
    entries
}

fn seed(store: &Store, name: &str, kind: PaneKind) -> RecoveryTarget {
    let mut lease = store.reserve(name).unwrap();
    let mut snapshot = layout(PaneData::default());
    snapshot.panes[0].kind = kind;
    snapshot.panes[0].start_dir = store.root.join("no-longer-present");
    let mut state = lease.state.clone();
    state.layout = Some(snapshot);
    lease.commit(state).unwrap();
    // Same PID, different creation time simulates a departed owner.
    let mut old = serde_json::to_value(&store.owner).unwrap();
    old["created"] = 1.into();
    disk::atomic_write(
        &lease.dir.join("owner.json"),
        &serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    RecoveryTarget {
        name: name.into(),
        id: lease.state.workspace_id.clone(),
        generation: lease.state.saved_generation,
    }
}

fn block_index(store: &Store) -> File {
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(store.index_path(NAME))
        .unwrap()
}

#[test]
fn failed_initial_save_releases_server_and_owner_for_same_server_recovery() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let target = seed(store, NAME, PaneKind::SshPlaceholder);
    let mut blocker = None;
    // Acquire only after the epoch has committed. Blocking before the
    // request would test the reservation instead of Session::save_initial.
    let error = h
        .server
        .open_session(
            NAME.into(),
            launch(),
            |_| {
                let (layout, writer) = store.recover_session(&target)?;
                blocker = Some(block_index(store));
                Ok((Some(layout), Some(writer)))
            },
            true,
        )
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("save unconfirmed"),
        "{error:#}"
    );
    drop(blocker);
    assert!(h.server.get(NAME).is_err());
    let mut retry = target.clone();
    retry.generation += 1;
    assert_eq!(
        list(&h).into_iter().map(|e| e.target).collect::<Vec<_>>(),
        [retry.clone()]
    );
    let mut view = None;
    assert!(
        h.server
            .recovery_request(
                &mut view,
                Request::Recover {
                    target,
                    launch: launch()
                }
            )
            .is_err()
    );
    assert!(view.is_none());
    assert!(matches!(
        h.server
            .recovery_request(
                &mut view,
                Request::Recover {
                    target: retry.clone(),
                    launch: launch()
                }
            )
            .unwrap(),
        Reply::Ok
    ));
    assert!(view.is_some());
    assert!(list(&h).is_empty());
    let active = store.saved(NAME);
    assert_eq!(active.workspace_id, retry.id);
    assert_eq!(active.saved_generation, retry.generation + 2);
    assert_eq!(active.last_run_epoch, 3);
    assert_eq!(active.shutdown_state, ShutdownState::Running);
    h.ok(&mut view, Request::Close { name: NAME.into() });
    let closed = store.saved(NAME);
    assert_eq!(closed.saved_generation, active.saved_generation + 1);
    assert_eq!(closed.shutdown_state, ShutdownState::Deleted);
    assert!(closed.layout.is_none());
    assert!(list(&h).is_empty());
    assert!(h.server.get(NAME).is_err());
}

#[test]
fn selected_ssh_and_missing_local_directory_save_local_shell_in_next_generation() {
    for kind in [PaneKind::SshPlaceholder, PaneKind::Local] {
        let (_root, h) = isolated();
        let store = h.server.store.as_ref().unwrap();
        let target = seed(store, NAME, kind);
        let expected_generation = target.generation + 3; // epoch, publication, new cwd
        let dir = store.root.join(&target.id);
        let shell = launch();
        let cwd = PathBuf::from(&shell.cwd);
        let mut view = None;
        assert!(matches!(
            h.server
                .recovery_request(
                    &mut view,
                    Request::Recover {
                        target: target.clone(),
                        launch: shell
                    }
                )
                .unwrap(),
            Reply::Ok
        ));
        if kind == PaneKind::SshPlaceholder {
            let snapshot = h.snapshot(&mut view);
            assert_eq!(snapshot.dormant[0].state, DormantState::SshPlaceholder);
            let before = store.saved(NAME);
            assert_eq!(before.saved_generation, expected_generation - 1);
            assert_eq!(
                before.layout.unwrap().panes[0].kind,
                PaneKind::SshPlaceholder
            );
            h.command(
                &mut view,
                Some(snapshot.layout_revision),
                Command::FocusPane(snapshot.active),
            );
        }
        h.wait(&mut view, ready_pid);
        // The probe can become visible before the writer confirms its save.
        // No later layout command may supply the missing commit.
        let deadline = Instant::now() + Duration::from_secs(15);
        let saved = loop {
            if let Ok(state) = disk::read(&dir)
                && state.saved_generation >= expected_generation
            {
                break state;
            }
            assert!(
                Instant::now() < deadline,
                "shell directory was not committed"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(saved.workspace_id, target.id);
        assert_eq!(saved.saved_generation, expected_generation);
        let layout = saved.layout.unwrap();
        assert_eq!(layout.panes.len(), 1);
        assert_eq!(layout.panes[0].id, 0);
        assert_eq!(layout.panes[0].kind, PaneKind::Local);
        assert_eq!(layout.panes[0].start_dir, cwd);
        assert!(layout.panes[0].data.resume.is_none());
        h.ok(&mut view, Request::Close { name: NAME.into() });
    }
}

#[test]
fn mixed_registry_lists_only_valid_recoverable_workspaces() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let valid = seed(store, "valid", PaneKind::Local);
    let corrupt = seed(store, "damaged", PaneKind::Local);
    let damaged = store.index_path(&corrupt.name);
    disk::atomic_write(&damaged, b"broken").unwrap();
    let mut foreign = Store::isolated(store.root.clone()).unwrap();
    foreign.sid = "S-1-0-0".into();
    let other_sid = seed(&foreign, "other-user", PaneKind::Local);
    foreign.sid = store.sid.clone();
    foreign.owner.build = "other-build".into();
    let other_build = seed(&foreign, "other-build", PaneKind::Local);
    let conflict = store.reserve("other-build").err().unwrap().to_string();
    assert!(conflict.contains("use the original laztty executable"));
    assert!(conflict.contains("laztty session recover other-build --discard"));
    let ambiguous = start(store);
    drop(ambiguous);
    let second = seed(store, "another", PaneKind::SshPlaceholder);
    let listed = list(&h);
    assert!(listed[1].reason.contains("different build"));
    assert_eq!(
        listed.into_iter().map(|e| e.target).collect::<Vec<_>>(),
        [second, other_build.clone(), valid]
    );
    for target in [corrupt, other_sid] {
        assert!(
            h.server
                .recovery_request(&mut None, Request::Discard { target })
                .is_err()
        );
    }
    assert_eq!(std::fs::read(damaged).unwrap(), b"broken");
    // A newer build cannot launch or silently overwrite this workspace.
    let saved = store.saved(&other_build.name);
    let error = h
        .server
        .recovery_request(
            &mut None,
            Request::Recover {
                target: other_build.clone(),
                launch: launch(),
            },
        )
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("laztty session recover other-build --discard")
    );
    assert_eq!(store.saved(&other_build.name), saved);
    let reply = h
        .server
        .recovery_request(
            &mut None,
            Request::Discard {
                target: other_build.clone(),
            },
        )
        .unwrap();
    assert!(matches!(reply, Reply::Ok));
    let fresh = store.reserve(&other_build.name).unwrap();
    assert_ne!(fresh.state.workspace_id, other_build.id);
    assert_eq!(fresh.state.build_id, store.owner.build);
}

#[test]
fn different_build_discard_rechecks_owner_and_generation_under_lock() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let mut foreign = Store::isolated(store.root.clone()).unwrap();
    foreign.owner.build = "old".into();
    let target = seed(&foreign, "project", PaneKind::Local);
    assert_eq!(list(&h)[0].target, target);
    let before = store.saved("project");
    let owner = store.root.join(&target.id).join("owner.json");
    let prior = std::fs::read(&owner).unwrap();
    // Simulate replacement by a still-live owner after the list was read.
    disk::atomic_write(&owner, &serde_json::to_vec(&foreign.owner).unwrap()).unwrap();
    assert!(list(&h).is_empty());
    assert!(store.discard(&target).is_err());
    disk::atomic_write(&owner, &prior).unwrap();
    let stale = RecoveryTarget {
        generation: target.generation + 1,
        ..target
    };
    assert!(store.discard(&stale).is_err());
    assert_eq!(store.saved("project"), before);
    let conflict = store.reserve("project").err().unwrap().to_string();
    assert!(conflict.contains("laztty session recover project --discard"));
}

#[test]
fn invalid_recovery_launch_does_not_advance_the_saved_generation() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let target = seed(store, NAME, PaneKind::Local);
    for invalid in [
        Launch {
            default_command: vec!["   ".into()],
            ..launch()
        },
        Launch {
            default_command: vec!["shell".into(), "bad\0arg".into()],
            ..launch()
        },
        Launch {
            ssh_host: Some("test-host".parse().unwrap()),
            ..launch()
        },
        Launch {
            grid: (0, 0),
            ..launch()
        },
        fixture(),
    ] {
        let mut view = None;
        let request = Request::Recover {
            target: target.clone(),
            launch: invalid,
        };
        assert!(h.server.recovery_request(&mut view, request).is_err());
        assert!(view.is_none());
        assert_eq!(list(&h)[0].target, target);
    }
}

#[test]
fn failed_discard_releases_starting_slot_before_same_name_retry() {
    let (_root, h) = isolated();
    let store = h.server.store.as_ref().unwrap();
    let target = seed(store, NAME, PaneKind::Local);
    let request = || Request::Discard {
        target: target.clone(),
    };
    let blocker = block_index(store);
    let error = h
        .server
        .recovery_request(&mut None, request())
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("index.json"), "{error:#}");
    drop(blocker);
    assert_eq!(list(&h)[0].target, target);
    assert!(matches!(
        h.server.recovery_request(&mut None, request()).unwrap(),
        Reply::Ok
    ));
    let saved = store.saved(NAME);
    assert_eq!(saved.shutdown_state, ShutdownState::Deleted);
    assert_eq!(saved.saved_generation, target.generation + 1);
    assert!(list(&h).is_empty());
    // A successful discard must also release the in-memory reservation.
    let key = h.server.reserve(NAME.into()).unwrap();
    h.server.remove(&key);
}
