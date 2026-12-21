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

#[test]
fn signed_helper_requires_the_exact_registration_and_staged_client() -> Result<()> {
    use super::super::tests::signed::{pins, signed_fixture};
    let (_temp, registry, source) = signed_fixture()?;
    let staged = registry.stage_split(&source, pins())?;
    let dir = registry.split_dir();
    let exe = staged.path(Role::Client);
    let path = registry.instance_file(&dir);
    let expected = registration(&registry);
    let binding = serde_json::to_string(&expected)?;
    #[cfg(not(feature = "server-bin"))]
    assert_eq!(
        generation_list(&binding).unwrap_err().to_string(),
        "expected a signed split generation"
    );
    atomic_write(&path, binding.as_bytes())?;
    let lease = registered_lease(&registry, &dir, &exe, &expected)?;
    assert!(
        open_private_lock(&dir.join("in-use.lock"))?
            .try_lock()
            .is_err()
    );
    drop(lease);
    assert!(registered_lease(&registry, &dir, &source.path(Role::Client), &expected).is_err());

    let mut different = registration(&registry);
    different.owner.instance = "different-instance".into();
    assert!(registered_lease(&registry, &dir, &exe, &different).is_err());
    different.owner = expected.owner.clone();
    different.wire += 1;
    assert!(registered_lease(&registry, &dir, &exe, &different).is_err());
    fs::remove_file(&path)?;
    assert!(registered_lease(&registry, &dir, &exe, &expected).is_err());
    Ok(())
}

#[test]
fn previous_generation_pins_both_verified_layouts_without_fallback() -> Result<()> {
    use super::super::tests::signed::{pins, signed_fixture};
    let (_temp, registry, source) = signed_fixture()?;
    let staged = registry.stage_split(&source, pins())?;
    let dir = registry.split_dir();
    let exe = staged.path(Role::Client);
    drop(staged);
    let mut runtime = Runtime {
        _lease: pin(&dir)?,
        dir,
        build: registry.build.clone(),
        registration: None,
        split: true,
    };
    runtime.with_client(pins(), |path| {
        assert_eq!(path, exe);
        assert!(fs::write(path, b"replacement").is_err());
        Ok(())
    })?;
    fn do_not_run(_: &Path) -> Result<()> {
        panic!("unverified client was selected");
    }
    assert!(runtime.with_client(&[], do_not_run).is_err());
    runtime.split = false;
    let error = runtime.with_client::<()>(pins(), do_not_run).unwrap_err();
    assert_eq!(
        error.to_string(),
        "split material in a legacy runtime directory"
    );

    let (_root, legacy) = fixture();
    let dir = legacy.stage(None)?;
    let legacy = Runtime {
        _lease: pin(&dir)?,
        dir,
        build: legacy.build.clone(),
        registration: None,
        split: false,
    };
    legacy.with_client(&[], |path| {
        assert_eq!(path, legacy.dir.join(FILES[0]));
        assert!(fs::write(path, b"replacement").is_err());
        Ok(())
    })?;
    atomic_write(&legacy.dir.join("conpty.dll"), b"replacement")?;
    let error = legacy.with_client::<()>(&[], do_not_run).unwrap_err();
    assert!(
        error.to_string().contains("runtime hash mismatch"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn list_follows_only_the_registered_real_pipe_peer() -> Result<()> {
    use crate::session_pipe::{connected, tests::endpoint};
    let endpoint = endpoint(Scope::Logon);
    let build = &endpoint.build;
    let make_entry = || -> Result<Registration> {
        Ok(Registration {
            wire: wire::VERSION,
            owner: Owner::current(build, "native-pipe-test", &endpoint.name)?,
        })
    };
    let mut fresh = make_entry()?;
    fresh.owner.endpoint.push_str("-other");
    let error = list_registered(&endpoint, &fresh, Endpoint::server).unwrap_err();
    assert_eq!(error.to_string(), "unexpected generation endpoint");

    let security = endpoint.identity.security(Scope::Logon)?;
    let rejected = endpoint.create(&security, true)?;
    let mut wrong_pid = make_entry()?;
    wrong_pid.owner.pid = 0;
    let error = list_registered(&endpoint, &wrong_pid, Endpoint::server).unwrap_err();
    assert_eq!(error.to_string(), "generation process changed");
    drop(rejected);

    let mut server = endpoint.create(&security, true)?;
    let cancel = server.clone();
    let fresh = make_entry()?;
    let worker = thread::spawn(move || -> Result<()> {
        assert!(connected(&server)?);
        assert!(matches!(wire::read(&mut server)?, Request::Hello { .. }));
        wire::write(
            &mut server,
            &Reply::Hello {
                version: fresh.wire,
                build: fresh.owner.build,
                instance: fresh.owner.instance,
                server_pid: fresh.owner.pid,
                host_desktop: true,
            },
        )?;
        assert!(matches!(
            wire::read_with(&mut server, wire::WireCodec::Binary)?,
            Request::List
        ));
        wire::write_with(
            &mut server,
            &Reply::Sessions(vec!["old session".into()]),
            wire::WireCodec::Binary,
        )
    });
    let names = list_registered(&endpoint, &make_entry()?, |endpoint, pipe| {
        endpoint.authenticate_server(pipe, PeerImage::Legacy(build))
    });
    if names.is_err() {
        cancel.cancel();
    }
    worker.join().unwrap()?;
    assert_eq!(names?, ["old session"]);
    Ok(())
}

#[test]
fn delegated_reader_requires_a_framed_list_and_successful_child_exit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let exe = PathBuf::from(std::env::var_os("SystemRoot").context("missing SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let reply = |frame: Reply, suffix: &str| -> Result<Vec<String>> {
        let mut bytes = Vec::new();
        wire::write(&mut bytes, &frame)?;
        fs::write(root.path().join("frame"), bytes)?;
        let mut command = Command::new(&exe);
        command.current_dir(root.path()).args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "$b=[IO.File]::ReadAllBytes((Join-Path $pwd 'frame'));[Console]::OpenStandardOutput().Write($b,0,$b.Length);{suffix}"
            ),
        ]);
        child_list(&mut command)
    };
    let list = || Reply::Sessions(vec!["lab_日本語".into(), "another session".into()]);
    assert_eq!(reply(list(), "exit 0")?, ["lab_日本語", "another session"]);
    let status = reply(list(), "exit 5").unwrap_err();
    assert!(status.to_string().contains("exited with"), "{status:#}");
    assert_eq!(
        reply(Reply::Ok, "exit 0").unwrap_err().to_string(),
        "unexpected delegated generation list"
    );
    Ok(())
}
