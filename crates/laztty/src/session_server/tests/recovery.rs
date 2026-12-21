use super::*;
use crate::session_wire::{Control, ControlReply, DormantState};
use laztty_session::PaneProgram;

fn restore(h: &Harness, program: PaneProgram, mut launch: Launch) -> Option<Attachment> {
    launch.argv.clear();
    let cwd = std::env::current_dir().unwrap();
    let mut mux = Multiplexer::new((), (80, 24), cwd.clone(), program);
    mux.add_tab((), cwd, "old".into());
    let first = mux.tab_at(0).unwrap();
    let layout = mux.snapshot((first, 0), |_, _| ()).validate().unwrap();
    Some(
        h.server
            .open_session(NAME.into(), launch, |_| Ok((Some(layout), None)), true)
            .unwrap(),
    )
}

fn focus(h: &Harness, view: &mut Option<Attachment>, command: Command) {
    let revision = h.snapshot(view).layout_revision;
    h.command(view, Some(revision), command);
}

#[test]
fn first_view_starts_only_its_tab_and_two_views_share_one_terminal_per_pane() {
    let h = Harness::new();
    let mut a = restore(&h, "old".into(), fixture());
    let first = h.wait(&mut a, ready_pid);
    let session = h.server.get(NAME).unwrap();
    let ControlReply::Panes { panes } = session.control(Control::Panes {}).unwrap() else {
        panic!()
    };
    assert_eq!(panes.len(), 2);
    assert!(panes.iter().any(|p| p.pane_id == 1 && p.program.is_empty()));
    let mut b = Some(h.server.attach(session, true).unwrap());
    assert_eq!(h.wait(&mut b, ready_pid), first);
    focus(&h, &mut b, Command::FocusTab(1));
    let second = h.wait(&mut b, ready_pid);
    assert_ne!(first, second);
    assert_eq!(h.wait(&mut a, ready_pid), first);
    focus(&h, &mut a, Command::FocusTab(1));
    assert_eq!(h.wait(&mut a, ready_pid), second);
    focus(&h, &mut b, Command::FocusTab(0));
    assert_eq!(h.wait(&mut b, ready_pid), first);
    h.ok(&mut a, Request::Close { name: NAME.into() });
}

#[test]
fn ssh_placeholder_requires_explicit_local_selection_and_no_ssh_argv() {
    let h = Harness::new();
    let mut view = restore(&h, PaneProgram::SshPlaceholder, fixture());
    assert_eq!(
        h.snapshot(&mut view).dormant[0].state,
        DormantState::SshPlaceholder
    );
    focus(&h, &mut view, Command::FocusTab(1));
    h.wait(&mut view, ready_pid);
    focus(&h, &mut view, Command::FocusTab(0));
    assert_eq!(
        h.snapshot(&mut view).dormant[0].state,
        DormantState::SshPlaceholder
    );
    focus(&h, &mut view, Command::FocusPane(0));
    h.wait(&mut view, ready_pid);
    assert_eq!(h.snapshot(&mut view).active, 0);
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn failed_shell_stays_selectable_and_can_be_closed() {
    let h = Harness::new();
    let mut launch = fixture();
    launch.default_command = vec!["laztty-invalid-recovery-shell-test.exe".into()];
    let mut view = restore(&h, "old".into(), launch);
    h.wait(&mut view, |s| {
        s.dormant
            .iter()
            .any(|p| p.state == DormantState::Failed)
            .then_some(())
    });
    assert!(h.snapshot(&mut view).panes.is_empty());
    focus(&h, &mut view, Command::ClosePane(0));
    h.wait(&mut view, |s| {
        s.dormant
            .iter()
            .any(|p| p.id == 1 && p.state == DormantState::Failed)
            .then_some(())
    });
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn storageless_local_create_starts_normally_but_recover_explains_missing_storage() {
    let h = Harness::new();
    assert!(h.server.store.is_none());
    let mut launch = fixture();
    launch.program_resume = true;
    launch.resume_rules.push(wire::ProgramRule {
        image: "C:/app.exe".into(),
        cwd_under: "C:/".into(),
        args: vec![],
    });
    let mut view = None;
    h.ok(
        &mut view,
        Request::Create {
            name: NAME.into(),
            launch,
        },
    );
    assert!(h.wait(&mut view, ready_pid) > 0);
    let err = h
        .server
        .request(
            &mut None,
            Request::Recover {
                target: wire::RecoveryTarget {
                    name: NAME.into(),
                    id: "old".into(),
                    generation: 1,
                },
                launch: fixture(),
            },
            std::process::id(),
        )
        .err()
        .expect("Recover needs a store");
    assert_eq!(err.to_string(), "workspace storage unavailable");
    h.ok(&mut view, Request::Close { name: NAME.into() });
}

#[test]
fn recovery_requires_an_authenticated_local_owner_on_the_actual_pipe() {
    for (scope, access, bridge, allowed) in [
        (Scope::Logon, Access::Owner, false, true),
        (Scope::Logon, Access::Guest, false, false),
        (Scope::SshShare, Access::Owner, false, false),
        (Scope::SshShare, Access::Owner, true, false),
        (Scope::SshShare, Access::Guest, true, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut h = Harness::new();
        h.server.scope = scope;
        h.server.store = Some(crate::persistence::Store::isolated(root.path().join("v1")).unwrap());
        let (mut server, mut client) = session_pipe::tests::window_test_pair();
        let task = thread::spawn(move || {
            let _ = h
                .server
                .serve(&mut server, scope, access, std::process::id());
        });
        let hello = if bridge {
            Request::BridgeHello {
                version: wire::VERSION,
                build: "test".into(),
            }
        } else {
            Request::Hello {
                version: wire::VERSION,
                build: "test".into(),
            }
        };
        wire::write(&mut client, &hello).unwrap();
        assert!(matches!(
            wire::read::<Reply>(&mut client).unwrap(),
            Reply::Hello { .. }
        ));
        wire::write_with(
            &mut client,
            &Request::ListRecoverable,
            wire::WireCodec::Binary,
        )
        .unwrap();
        match wire::read_with::<Reply>(&mut client, wire::WireCodec::Binary).unwrap() {
            Reply::Recoverable(entries) => assert!(allowed && entries.is_empty()),
            Reply::Error(message) => {
                assert!(!allowed);
                assert_eq!(
                    message,
                    "workspace recovery requires a local owner connection"
                );
            }
            _ => panic!("unexpected list result"),
        }
        wire::write_with(&mut client, &Request::List, wire::WireCodec::Binary).unwrap();
        assert!(
            matches!(wire::read_with::<Reply>(&mut client, wire::WireCodec::Binary).unwrap(),Reply::Sessions(names) if names.is_empty())
        );
        drop(client);
        task.join().unwrap();
    }
}

#[test]
fn server_reports_version_and_build_mismatch_before_accepting_session_commands() {
    for (version, build, why) in [
        (2, "test", "protocol version"),
        (wire::VERSION, "other", "session build"),
    ] {
        for bridge in [false, true] {
            let mut h = Harness::new();
            let scope = if bridge {
                Scope::SshShare
            } else {
                Scope::Logon
            };
            h.server.scope = scope;
            let (mut server, mut client) = session_pipe::tests::window_test_pair();
            let task = thread::spawn(move || {
                h.server
                    .serve(&mut server, scope, Access::Owner, std::process::id())
            });
            let build = build.to_owned();
            let hello = if bridge {
                Request::BridgeHello { version, build }
            } else {
                Request::Hello { version, build }
            };
            wire::write(&mut client, &hello).unwrap();
            assert!(
                matches!(wire::read::<Reply>(&mut client).unwrap(), Reply::Error(reason) if reason.contains(why)),
                "{why}"
            );
            drop(client);
            task.join().unwrap().unwrap();
        }
    }
}
