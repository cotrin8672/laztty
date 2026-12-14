use super::*;
use crate::session_server::persistence::Store;
use crate::session_wire::{Control, ControlReply};
use laztty_session::Direction;
use std::{fs::File, os::windows::fs::OpenOptionsExt};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

fn harness() -> (tempfile::TempDir, Harness) {
    let root = tempfile::tempdir().unwrap();
    let mut h = Harness::new();
    h.server.store = Some(Store::isolated(root.path().join("v1")).unwrap());
    (root, h)
}

fn block_commit(store: &Store) -> File {
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(store.index_path(NAME))
        .unwrap()
}

#[test]
fn only_create_auto_marks_a_workspace_for_automatic_cleanup() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let close = |request, automatic| {
        let mut view = None;
        h.ok(&mut view, request);
        let name = view.as_ref().unwrap().session.key().name.to_string();
        let index = store.index_path(&name);
        let marker = index.with_file_name("automatic.json");
        assert_eq!(marker.try_exists().unwrap(), automatic, "{name}");
        h.ok(&mut view, Request::Close { name });

        // Simulate a previous owner whose PID has since been reused.
        let path = index.with_file_name("owner.json");
        let mut owner: serde_json::Value =
            serde_json::from_reader(File::open(&path).unwrap()).unwrap();
        owner["created"] = serde_json::json!(1);
        std::fs::write(path, serde_json::to_vec(&owner).unwrap()).unwrap();
        index
    };
    let manual = close(
        Request::Create {
            name: "session-test-1".into(),
            launch: fixture(),
        },
        false,
    );
    let automatic = close(Request::CreateAuto { launch: fixture() }, true);
    assert_eq!(store.prune_automatic().unwrap(), 1);
    assert!(manual.is_file());
    assert!(!automatic.try_exists().unwrap());
}

#[test]
fn control_split_commits_immediately_and_adjust_persists_without_blocking() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let original = h.snapshot(&mut view).active;
    let session = h.server.get(NAME).unwrap();
    let ControlReply::Created { pane_id, .. } = session
        .control(Control::Split {
            pane_id: original,
            direction: Direction::Right,
            cwd: None,
            argv: Vec::new(),
        })
        .unwrap()
    else {
        panic!("split did not create a pane")
    };
    let split = store.saved(NAME);
    assert_eq!(split.saved_generation, 2);
    let layout = split.layout.unwrap();
    assert_eq!(layout.last_location.1, original);
    assert!(layout.panes.iter().any(|p| p.id == pane_id));

    // An urgent write here would fail while the index cannot be replaced.
    let adjust = |view: &mut Option<Attachment>| {
        let revision = h.snapshot(view).layout_revision;
        h.command(
            view,
            Some(revision),
            Command::Adjust {
                direction: Direction::Right,
                cells: 3,
            },
        );
    };
    let blocker = block_commit(store);
    adjust(&mut view);
    assert_eq!(store.saved(NAME).saved_generation, 2);
    drop(blocker);
    adjust(&mut view);
    let resized = h.snapshot(&mut view);
    let width = resized
        .panes
        .iter()
        .find(|p| p.id == original)
        .unwrap()
        .rect[2];
    let restore = |snapshot: laztty_session::MuxSnapshot<_>| {
        Multiplexer::restore(snapshot.validate().unwrap(), resized.grid, |_, _, _| {
            ((), "test".into())
        })
        .pane_rect(original)
        .unwrap()
        .w
    };
    assert_ne!(restore(layout), width);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if restore(store.saved(NAME).layout.unwrap()) == width {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "adjusted split did not reach disk"
        );
        h.receive(deadline.min(Instant::now() + Duration::from_millis(25)));
    }
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn saves_the_logical_layout_not_runtime_data_and_keeps_deletions_after_detach() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut launch = fixture();
    launch
        .env
        .push(("LAZTTY_STORE_DUMMY".into(), "never-on-disk".into()));
    let mut view = Some(h.server.create(NAME.into(), launch, None).unwrap());
    h.wait(&mut view, ready_pid);
    let initial = h.snapshot(&mut view);
    let first = store.saved(NAME);
    assert_eq!(first.saved_generation, 1);
    let encoded = serde_json::to_string(&first).unwrap();
    assert!(!encoded.contains("never-on-disk"));
    assert!(!encoded.contains(PTY_PROBE));
    h.command(
        &mut view,
        Some(initial.layout_revision),
        Command::Split(Direction::Right),
    );
    h.wait(&mut view, ready_pid);
    let split = h.snapshot(&mut view);
    let second = store.saved(NAME);
    assert_eq!(second.saved_generation, 2);
    let layout = second.layout.unwrap();
    assert_eq!(layout.last_location.1, split.active);
    assert_eq!(layout.panes.len(), 2);
    h.command(
        &mut view,
        Some(split.layout_revision),
        Command::FocusPane(initial.active),
    );
    // A structural change fences the pending focus save.
    h.command(
        &mut view,
        Some(split.layout_revision),
        Command::ClosePane(split.active),
    );
    let closed = store.saved(NAME);
    let layout = closed.layout.unwrap();
    assert_eq!(layout.last_location.1, initial.active);
    assert_eq!(layout.panes.len(), 1);
    assert!(layout.next_pane_id > split.active);
    h.enter_line(&mut view, initial.active, "QUIT");
    drop(view);
    let deadline = Instant::now() + Duration::from_secs(15);
    while h.server.get(NAME).is_ok() {
        assert!(
            h.receive(deadline),
            "natural exit did not unregister the session"
        );
    }
    assert!(store.saved(NAME).layout.is_none());
}

#[test]
fn failed_close_never_acknowledges_or_releases_the_name_until_retried() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    let before = store.saved(NAME);
    let blocker = block_commit(store);
    let close = || Request::Close { name: NAME.into() };
    assert!(
        h.server
            .request(&mut view, close(), std::process::id())
            .is_err()
    );
    assert_eq!(store.saved(NAME), before);
    assert!(h.server.get(NAME).is_ok());
    assert!(!h.server.get(NAME).unwrap().output_ready());
    let attachment = view.as_ref().unwrap();
    assert!(
        attachment
            .session
            .command(attachment.id, None, None, Command::TakeSize)
            .is_err()
    );
    assert!(store.create(NAME).is_err());
    drop(blocker);
    h.ok(&mut view, close());
    assert!(h.server.get(NAME).is_err());
    let removed = store.saved(NAME);
    assert!(removed.layout.is_none());
    assert_eq!(removed.saved_generation, before.saved_generation + 1);
    let mut new = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    assert_ne!(store.saved(NAME).workspace_id, before.workspace_id);
    // A stale view cannot tombstone the replacement.
    view.unwrap().session.close().unwrap();
    assert!(store.saved(NAME).layout.is_some());
    h.ok(&mut new, close());
}

#[test]
fn natural_exit_retries_nonsharing_deletion_and_hides_the_ended_session() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let session = h.server.get(NAME).unwrap();
    let pane = h.snapshot(&mut view).active;
    // Simulate a briefly unavailable index without a sharing violation.
    // This used to exhaust the only retry and leave an inert list entry.
    let index = store.index_path(NAME);
    let held = index.with_extension("unavailable");
    std::fs::rename(&index, &held).unwrap();
    h.enter_line(&mut view, pane, "QUIT");
    let deadline = Instant::now() + Duration::from_secs(15);
    while session.is_running() {
        assert!(h.receive(deadline), "last child did not exit");
    }
    while session.save_failures() < 2 {
        assert!(Instant::now() < deadline, "missing deletion retry");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(h.server.request(&mut None, Request::List, std::process::id()).unwrap(),
        Reply::Sessions(names) if names.is_empty())
    );
    assert!(h.server.reserve(NAME.into()).is_err());
    assert!(h.server.attach(session, true).is_err());
    std::fs::rename(held, index).unwrap();
    while h.server.get(NAME).is_ok() {
        assert!(
            h.receive(deadline),
            "confirmed deletion did not release the name"
        );
    }
    assert!(store.saved(NAME).layout.is_none());
    let mut replacement = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.ok(&mut replacement, Request::Close { name: NAME.into() });
}

#[test]
fn natural_exit_retries_an_interrupted_save_and_releases_the_name() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let session = h.server.get(NAME).unwrap();
    let pane = h.snapshot(&mut view).active;
    session.panic_next_save(false);
    h.enter_line(&mut view, pane, "QUIT");
    let deadline = Instant::now() + Duration::from_secs(15);
    while h.server.get(NAME).is_ok() {
        assert!(h.receive(deadline), "interrupted deletion did not recover");
    }
    assert!(session.save_failures() >= 1);
    assert!(store.saved(NAME).layout.is_none());
    let mut next = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.ok(&mut next, Request::Close { name: NAME.into() });
}

#[test]
fn interrupted_save_rejects_close_until_the_deletion_is_confirmed() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    let before = store.saved(NAME);
    let session = h.server.get(NAME).unwrap();
    let blocker = block_commit(store);
    session.panic_next_save(false);
    let close = || Request::Close { name: NAME.into() };
    let err = h
        .server
        .request(&mut view, close(), std::process::id())
        .err()
        .unwrap();
    assert!(
        format!("{err:#}").contains("workspace save interrupted"),
        "{err:#}"
    );
    assert!(h.server.running_names().is_empty());
    assert!(h.server.reserve(NAME.into()).is_err());
    assert_eq!(store.saved(NAME), before);
    drop(blocker);
    h.ok(&mut view, close());
    assert!(h.server.get(NAME).is_err());
    assert!(store.saved(NAME).layout.is_none());
}

#[test]
fn close_after_an_interrupted_writer_commits_the_deletion() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let before = store.saved(NAME);
    let session = h.server.get(NAME).unwrap();
    session.panic_next_save(true);
    let error = session
        .control(Control::Split {
            pane_id: h.snapshot(&mut view).active,
            direction: Direction::Right,
            cwd: None,
            argv: Vec::new(),
        })
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("without confirmation"));
    assert_eq!(store.saved(NAME), before);
    h.ok(&mut view, Request::Close { name: NAME.into() });
    let deleted = store.saved(NAME);
    assert!(deleted.layout.is_none());
    assert_eq!(deleted.saved_generation, before.saved_generation + 1);
    assert!(store.create(NAME).is_ok());
}

#[test]
fn interrupted_writer_retries_deletion_without_false_confirmation() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let before = store.saved(NAME);
    let session = h.server.get(NAME).unwrap();
    let blocker = block_commit(store);
    session.panic_next_save(true);
    assert!(
        h.server
            .request(
                &mut view,
                Request::Close { name: NAME.into() },
                std::process::id()
            )
            .is_err()
    );
    assert!(h.server.running_names().is_empty());
    assert_eq!(store.saved(NAME), before);
    let attachment = view.as_ref().unwrap();
    assert!(
        session
            .command(attachment.id, None, None, Command::ClosePane(0))
            .is_err()
    );
    drop(blocker);
    let deadline = Instant::now() + Duration::from_secs(15);
    while h.server.get(NAME).is_ok() {
        assert!(
            h.receive(deadline),
            "restarted writer did not confirm deletion"
        );
    }
    assert!(matches!(
        session.command(attachment.id, None, None, Command::ClosePane(0)),
        Ok((Reply::Ended, true))
    ));
    session.close().unwrap();
    assert!(store.saved(NAME).layout.is_none());
    assert!(store.create(NAME).is_ok());
}

#[test]
fn persistent_deletion_failure_unregisters_and_preserves_the_last_save() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    let session = h.server.get(NAME).unwrap();
    let before = store.saved(NAME);
    let blocker = block_commit(store);
    assert!(
        h.server
            .request(
                &mut view,
                Request::Close { name: NAME.into() },
                std::process::id()
            )
            .is_err()
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while h.server.get(NAME).is_ok() {
        assert!(h.receive(deadline), "deletion did not exhaust retries");
    }
    drop(blocker);
    assert!(session.save_failures() > 1);
    assert!(h.server.reserve(NAME.into()).is_ok());
    assert!(session.close().is_err());
    assert_eq!(store.saved(NAME), before);
    let error = store.create(NAME).err().unwrap();
    assert!(
        error.to_string().contains("recover or discard"),
        "{error:#}"
    );
}

#[test]
fn failed_deletion_after_natural_exit_retries_without_another_command() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let attachment = view.as_ref().unwrap();
    let wake = attachment.session.view_wake(attachment.id).unwrap();
    let pane = h.snapshot(&mut view).active;
    // Even an ordinary reader can prevent MoveFileExW from replacing the
    // index. Use a handle without DELETE sharing to guarantee a conflict.
    let blocker = block_commit(store);
    h.enter_line(&mut view, pane, "QUIT");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !wake.is_closed() {
        assert!(h.receive(deadline), "last PTY did not exit");
    }
    let session = h.server.get(NAME).unwrap();
    while session.save_failures() < 2 {
        assert!(
            Instant::now() < deadline,
            "expected initial and retry failures"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(store.saved(NAME).layout.is_some());
    assert!(!session.output_ready());
    drop(blocker);
    while h.server.get(NAME).is_ok() {
        assert!(
            h.receive(deadline),
            "successful deletion retry must wake the server"
        );
    }
    assert!(store.saved(NAME).layout.is_none());
}

#[test]
fn unsupported_scopes_do_not_open_storage_and_errors_do_not_stop_the_server() {
    assert!(optional_store(Scope::SshShare, || panic!()).is_none());
    assert!(optional_store(Scope::Logon, || anyhow::bail!("unavailable")).is_none());
}

#[test]
fn failed_first_attachment_releases_the_name_without_publishing() {
    let (_root, h) = harness();
    h.server.next_attachment.store(u64::MAX, Ordering::Relaxed);
    let err = h.server.create(NAME.into(), fixture(), None).err().unwrap();
    assert!(err.to_string().contains("identifier space exhausted"));
    h.server.next_attachment.store(1, Ordering::Relaxed);
    let view = h.server.create(NAME.into(), fixture(), None).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| view.session.close());
        view.session.close().unwrap();
        first.join().unwrap().unwrap();
    });
    let saved = h.server.store.as_ref().unwrap().saved(NAME);
    assert!(saved.layout.is_none());
    assert_eq!(saved.saved_generation, 2);
}

#[test]
fn failed_structural_save_is_retried_even_without_another_edit() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    let pane = h.snapshot(&mut view).active;
    let blocker = block_commit(store);
    let err = h
        .server
        .get(NAME)
        .unwrap()
        .control(Control::Split {
            pane_id: pane,
            direction: Direction::Right,
            cwd: None,
            argv: Vec::new(),
        })
        .err()
        .unwrap();
    assert!(err.to_string().contains("save unconfirmed"));
    assert_eq!(store.saved(NAME).saved_generation, 1);
    drop(blocker);
    let deadline = Instant::now() + Duration::from_secs(15);
    while store.saved(NAME).layout.unwrap().panes.len() != 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn failed_initial_save_releases_the_unpublished_session() {
    let (_root, h) = harness();
    let mut invalid = fixture();
    invalid.argv = vec!["must-not-start-this-command.exe".into()];
    let mux = Multiplexer::new(
        (),
        (80, 24),
        std::path::PathBuf::from("relative"),
        "old".into(),
    );
    let id = mux.active_id();
    let layout = mux
        .snapshot((mux.tab_for_pane(id).unwrap(), id), |_, _| ())
        .validate()
        .unwrap();
    let err = h
        .server
        .create(NAME.into(), invalid, Some(layout))
        .err()
        .unwrap();
    assert!(
        format!("{err:#}").contains("invalid pane directory"),
        "{err:#}"
    );
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn repeated_close_of_a_removed_pane_still_confirms_the_latest_layout() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    let before = h.snapshot(&mut view);
    h.command(
        &mut view,
        Some(before.layout_revision),
        Command::Split(Direction::Right),
    );
    let split = h.snapshot(&mut view);
    let blocker = block_commit(store);
    let close = |view: &mut Option<Attachment>| {
        let revision = h.snapshot(view).layout_revision;
        let attachment = view.as_ref().unwrap();
        attachment.session.command(
            attachment.id,
            Some(revision),
            None,
            Command::ClosePane(split.active),
        )
    };
    for _ in 0..2 {
        let err = close(&mut view)
            .err()
            .expect("unconfirmed close must not be acknowledged");
        assert!(err.to_string().contains("save unconfirmed"), "{err:#}");
    }
    assert_eq!(store.saved(NAME).layout.unwrap().panes.len(), 2);
    drop(blocker);
    close(&mut view).unwrap();
    let layout = store.saved(NAME).layout.unwrap();
    assert_eq!(layout.panes.len(), 1);
    assert_eq!(layout.panes[0].id, before.active);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn panic_retains_the_last_committed_layout_even_after_a_stale_close() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let view = h.server.create(NAME.into(), fixture(), None).unwrap();
    let saved = store.saved(NAME);
    std::thread::scope(|scope| {
        let result = scope.spawn(|| view.session.poison_live_for_test()).join();
        assert!(result.is_err());
    });
    assert!(view.session.output_ready());
    assert!(view.session.close().is_err());
    let deadline = Instant::now() + Duration::from_secs(15);
    while h.server.get(NAME).is_ok() {
        assert!(h.receive(deadline), "abandoned session still registered");
    }
    drop(view);
    assert_eq!(store.saved(NAME), saved);
    assert!(store.create(NAME).is_err());
}

#[test]
fn control_resize_then_focus_and_partial_child_exit_each_reach_disk_without_followup_edits() {
    let (_root, h) = harness();
    let store = h.server.store.as_ref().unwrap();
    let mut view = Some(h.server.create(NAME.into(), fixture(), None).unwrap());
    h.wait(&mut view, ready_pid);
    let original = h.snapshot(&mut view).active;
    let session = h.server.get(NAME).unwrap();
    let ControlReply::Created { pane_id, .. } = session
        .control(Control::Split {
            pane_id: original,
            direction: Direction::Right,
            cwd: None,
            argv: Vec::new(),
        })
        .unwrap()
    else {
        panic!("missing new pane")
    };
    let saved = store.saved(NAME);
    let split = saved.layout.unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let wait_change = |generation| loop {
        let saved = store.saved(NAME);
        if saved.saved_generation > generation {
            break saved;
        }
        assert!(
            Instant::now() < deadline,
            "no new generation after {generation}"
        );
        h.receive(deadline.min(Instant::now() + Duration::from_millis(20)));
    };
    assert!(matches!(
        session
            .control(Control::Resize {
                pane_id: original,
                direction: Direction::Right,
                cells: 3
            })
            .unwrap(),
        ControlReply::Resized { resized: true }
    ));
    let resized = wait_change(saved.saved_generation);
    assert_ne!(resized.layout.unwrap().tabs[0].layout, split.tabs[0].layout);
    h.command(
        &mut view,
        None,
        Command::Input {
            pane: original,
            follow_selection: false,
            input: Input::Focus(true),
        },
    );
    assert!(matches!(
        session
            .control(Control::Focus {
                pane_id: original,
                direction: Direction::Right
            })
            .unwrap(),
        ControlReply::Focused { moved: true }
    ));
    let focused = wait_change(resized.saved_generation);
    assert_eq!(focused.layout.unwrap().last_location.1, pane_id);
    h.wait(&mut view, ready_pid);
    h.enter_line(&mut view, pane_id, "QUIT");
    let exited = wait_change(focused.saved_generation).layout.unwrap();
    assert_eq!(exited.panes.len(), 1);
    assert_eq!(exited.panes[0].id, original);
    assert_eq!(exited.last_location.1, original);
    assert_eq!(exited.next_pane_id, split.next_pane_id);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}
