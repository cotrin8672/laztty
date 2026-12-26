use super::*;
use wire::{DormantPane, DormantState, ProgramAction, ProgramPrompt};

fn prompt() -> ProgramPrompt {
    ProgramPrompt {
        id: 13,
        pane: 7,
        layout: 3,
        image: Some(r"C:\apps\editor.exe".into()),
        argv: vec!["editor".into(), "secret".into()],
        cwd: r"C:\work".into(),
        source: "reported".into(),
        reason: None,
        job: true,
        policy_eligible: false,
    }
}

fn snapshot(layout_revision: u64) -> Reply {
    Reply::Snapshot(Snapshot {
        revision: layout_revision,
        layout_revision,
        grid: (80, 24),
        active: 7,
        tab: 0,
        tabs: 1,
        labels: Vec::new(),
        panes: Vec::new(),
        surfaces: Vec::new(),
        dormant: vec![DormantPane {
            id: 7,
            rect: [0, 0, 80, 24],
            state: DormantState::ResumePending,
        }],
        scroll_ack: None,
        shell_events: Vec::new(),
    })
}

#[test]
fn program_commands_require_a_window_and_only_dismissing_a_prompt_can_omit_layout() {
    let (mut client, mut server) = test_connection(Some(Scope::Logon), true);
    for command in [
        Command::InspectProgram(7),
        Command::CancelPreparation(7),
        Command::DecideProgram {
            id: 13,
            action: ProgramAction::Resume,
        },
        Command::DecideProgram {
            id: 13,
            action: ProgramAction::Shell,
        },
        Command::DecideProgram {
            id: 13,
            action: ProgramAction::Cancel,
        },
    ] {
        let dismiss = matches!(
            command,
            Command::DecideProgram {
                action: ProgramAction::Cancel,
                ..
            }
        );
        assert_eq!(command.needs_layout(), !dismiss);
        assert_eq!(
            command.changes_selection(),
            !dismiss && !matches!(command, Command::CancelPreparation(_))
        );
        let mut decision = Request::Command {
            command,
            layout: None,
        };
        assert_eq!(validate_window_command(&decision).is_ok(), dismiss);
        if let Request::Command { layout, .. } = &mut decision {
            *layout = Some(3);
        }
        assert!(validate_window_command(&decision).is_ok());
        assert!(client.execute(decision).is_err());
    }
    assert!(
        client
            .execute(Request::PaneCommand {
                pane_id: 7,
                command: Command::UseShell(7)
            })
            .is_err()
    );
    write_control(&mut server, &Reply::Sessions(Vec::new())).unwrap();
    assert!(matches!(
        client.request(Request::List),
        Ok(Reply::Sessions(_))
    ));
    assert!(matches!(read_request(&mut server).unwrap(), Request::List));
}

#[test]
fn prompt_wakes_window_survives_repaint_and_expires_on_pending_layout_change() {
    let (mut client, mut server) = test_connection(Some(Scope::Logon), true);
    write_control(&mut server, &Reply::Ok).unwrap();
    client.prepare_window().unwrap();
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::StartWindow
    ));
    let (window, ready) = start_window(client);
    window.focus(true).unwrap();
    let mut reply = |view, program_prompt| {
        loop {
            match read_request(&mut server).unwrap() {
                Request::PollCells { .. } => break,
                Request::WindowFocus { .. } => {}
                _ => panic!("unexpected request"),
            }
        }
        write_reply(
            &mut server,
            &WindowReply {
                view_action: None,
                link: None,
                view,
                program_prompt,
                clipboard: None,
                clipboard_read: None,
                copied: None,
                notice: None,
                dnd: Vec::new(),
            },
        )
        .unwrap();
        ready.recv_timeout(TIMEOUT).unwrap();
    };
    reply(snapshot(3), None);
    assert!(window.take_update().unwrap().is_ok());
    reply(Reply::Unchanged, Some(prompt()));
    reply(snapshot(3), None);
    let offered = window.take_program_prompt().unwrap();
    assert_eq!(offered, prompt());
    assert!(window.take_program_prompt().is_none());
    assert!(window.program_prompt_current(&offered));
    assert!(window.take_update().unwrap().is_ok());
    assert!(window.program_prompt_current(&offered));
    window.focus(false).unwrap();
    assert!(!window.program_prompt_current(&offered));
    window.focus(true).unwrap();
    reply(snapshot(4), None);
    assert!(!window.program_prompt_current(&offered));
    assert!(window.take_update().unwrap().is_ok());
}
