use super::super::tests::{fixture, registration};
use super::*;
use std::time::Instant;

fn target() -> RecoveryTarget {
    RecoveryTarget {
        name: "work".into(),
        id: "a".repeat(32),
        generation: 7,
    }
}

#[test]
fn current_server_has_first_choice_only_for_running_sessions() {
    let running = Destination::Running("work");
    let current = || Ok(vec!["work".into()]);
    let unavailable = || anyhow::bail!("unreachable");
    assert!(!running.needs_lookup(false, unavailable).unwrap());
    assert!(!running.needs_lookup(true, current).unwrap());
    assert!(running.needs_lookup(true, || Ok(Vec::new())).unwrap());
    assert!(running.needs_lookup(true, unavailable).is_err());
    let saved = Destination::Saved("work");
    assert!(saved.needs_lookup(true, unavailable).unwrap());
}

#[test]
fn overlapping_names_are_selected_only_for_the_requested_operation() {
    let (_root, registry) = fixture();
    let dir = registry.stage(None).unwrap();
    let runtime = || Runtime {
        dir: dir.clone(),
        build: registry.build.clone(),
        registration: Some(registration(&registry)),
        split: false,
        _lease: pin(&dir).unwrap(),
    };
    let running = || (runtime(), vec!["work".into()], Vec::new());
    let saved = || {
        (
            runtime(),
            Vec::new(),
            vec![RecoveryEntry {
                target: target(),
                saved_at_unix_ms: 4,
                reason: "clean shutdown".into(),
            }],
        )
    };
    let mixed = || Catalog {
        routes: vec![running(), saved()],
    };
    let live = Destination::Running("work");
    let recovery = Destination::Saved("work");
    let mut names = vec!["work".into(), "other".into()];
    mixed().merge_names(&mut names);
    assert_eq!(names, ["other", "work"]);
    assert_eq!(
        mixed().select(live).unwrap().unwrap().1,
        Binding::Running("instance".into())
    );
    assert_eq!(
        mixed().select(recovery).unwrap().unwrap().1,
        Binding::Saved(target())
    );
    assert!(
        !mixed()
            .forward(Destination::Running("unknown"), false)
            .unwrap()
    );
    for (destination, duplicated) in [
        (live, vec![running(), running()]),
        (recovery, vec![saved(), saved()]),
    ] {
        let err = Catalog { routes: duplicated }
            .forward(destination, false)
            .unwrap_err();
        assert!(
            err.to_string().contains("ambiguous session generation"),
            "{err:#}"
        );
    }
}

#[test]
fn compatible_client_rejects_wrong_location_nested_routes_and_changed_instance() {
    let (_root, registry) = fixture();
    let dir = registry.stage(None).unwrap();
    let slot = OnceLock::new();
    let route = || Binding::Running("session-A".to_owned());
    let other = registry.source.join(FILES[0]);
    assert!(install(&slot, &other, &registry, route()).is_err());
    assert!(slot.get().is_none());
    let exe = dir.join(FILES[0]);
    install(&slot, &exe, &registry, route()).unwrap();
    assert!(install(&slot, &exe, &registry, Binding::Saved(target())).is_err());
    let binding = &slot.get().unwrap().binding;
    binding.check_instance("session-A").unwrap();
    assert!(binding.check_instance("session-B").is_err());
    binding
        .validate(Some(Destination::Running("work")))
        .unwrap();
    assert!(binding.validate(Some(Destination::Saved("work"))).is_err());
    assert!(binding.validate(None).is_err());
    assert!(binding.check_target(&target()).is_err());
}

#[test]
fn saved_route_rechecks_the_exact_workspace_in_the_new_instance() {
    let binding = Binding::Saved(target());
    binding.check_instance("new-server").unwrap();
    binding.validate(Some(Destination::Saved("work"))).unwrap();
    assert!(binding.validate(Some(Destination::Saved("other"))).is_err());
    assert!(
        binding
            .validate(Some(Destination::Running("work")))
            .is_err()
    );
    binding.check_target(&target()).unwrap();
    for changed in [
        RecoveryTarget {
            generation: 8,
            ..target()
        },
        RecoveryTarget {
            id: "b".repeat(32),
            ..target()
        },
        RecoveryTarget {
            name: "other".into(),
            ..target()
        },
    ] {
        assert!(binding.check_target(&changed).is_err());
    }
}

#[test]
fn nonresponsive_server_cannot_block_generation_discovery() {
    let (_root, registry) = fixture();
    let entry = registration(&registry);
    let (mut server, client) = crate::session_pipe::tests::window_test_pair();
    let (sender, result) = mpsc::channel();
    let started = Instant::now();
    let worker = thread::spawn(move || {
        let _ = sender.send(probe(client, &entry));
    });
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Hello { .. }
    ));
    // Keep the connection open without replying. The outer timer makes a
    // missing cancellation a bounded test failure.
    let outcome = result.recv_timeout(Duration::from_secs(8));
    let elapsed = started.elapsed();
    server.cancel();
    worker.join().unwrap();
    assert!(outcome.unwrap().is_err());
    assert!(
        elapsed >= Duration::from_secs(3),
        "probe ended early: {elapsed:?}"
    );
}
