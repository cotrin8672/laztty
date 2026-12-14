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
    let err = h.server.attach(session.clone(), false).err().unwrap();
    assert!(err.to_string().contains("update laztty"));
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
fn ask_requires_the_additional_feature_even_when_storage_is_available() {
    for (store, workspace, program) in [
        (true, true, false),
        (true, false, true),
        (false, true, true),
    ] {
        let mut names = Vec::new();
        let negotiated = RecoveryFeatures::negotiate(
            Scope::Logon,
            Access::Owner,
            store,
            workspace,
            program,
            &mut names,
        );
        assert_eq!(
            names.iter().any(|f| f == wire::FEATURE_STORAGE_UNAVAILABLE),
            !store && workspace
        );
        assert!(!negotiated.program);
        assert!(!names.iter().any(|f| f == wire::FEATURE_PROGRAM_RESUME));
        let mut launch = fixture();
        launch.program_resume = true;
        assert!(
            negotiated
                .check(&Request::Create {
                    name: NAME.into(),
                    launch
                })
                .is_err()
        );
        let request = Request::PaneCommand {
            pane_id: 0,
            command: Command::UseShell(0),
        };
        assert!(!guest_can_request(&request));
        assert!(negotiated.check(&request).is_err());
    }
}

#[test]
fn recovery_requires_owner_logon_and_explicit_capability_on_the_actual_pipe() {
    for (scope, access, bridge, opt_in, allowed) in [
        (Scope::Logon, Access::Owner, false, true, true),
        (Scope::Logon, Access::Owner, false, false, false),
        (Scope::Logon, Access::Guest, false, true, false),
        (Scope::SshShare, Access::Owner, false, true, false),
        (Scope::SshShare, Access::Owner, true, false, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut h = Harness::new();
        h.server.store = Some(
            crate::session_server::persistence::Store::isolated(root.path().join("v1")).unwrap(),
        );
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
                large_views: true,
                binary_wire: false,
            }
        } else {
            Request::Hello {
                version: wire::VERSION,
                build: "test".into(),
                large_views: true,
                binary_wire: false,
                workspace_recovery: opt_in,
                program_resume: true,
            }
        };
        wire::write(&mut client, &hello).unwrap();
        let Reply::Hello { features, .. } = wire::read::<Reply>(&mut client).unwrap() else {
            panic!()
        };
        assert_eq!(
            features
                .iter()
                .any(|f| f == wire::FEATURE_WORKSPACE_RECOVERY),
            allowed
        );
        assert_eq!(
            features.iter().any(|f| f == wire::FEATURE_PROGRAM_RESUME),
            allowed
        );
        wire::write(&mut client, &Request::ListRecoverable).unwrap();
        match wire::read::<Reply>(&mut client).unwrap() {
            Reply::Recoverable(entries) => assert!(allowed && entries.is_empty()),
            Reply::Error(_) => assert!(!allowed),
            _ => panic!("unexpected list result"),
        }
        wire::write(&mut client, &Request::List).unwrap();
        assert!(
            matches!(wire::read::<Reply>(&mut client).unwrap(),Reply::Sessions(names) if names.is_empty())
        );
        drop(client);
        task.join().unwrap();
    }
}
