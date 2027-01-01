use super::*;
use crate::session_wire::{Control, ControlReply, WheelScroll, WireCodec};
use laztty_session::{Direction, PaneProgram};
use std::path::PathBuf;

// Exercise the server's normal attachment, command and output paths without
// exposing a recovery flag or starting children during layout restoration.
fn restore(harness: &Harness, selected: u64) -> Option<Attachment> {
    restore_in(harness, selected, std::env::current_dir().unwrap())
}

fn restore_in(harness: &Harness, selected: u64, cwd: PathBuf) -> Option<Attachment> {
    let mut launch = fixture();
    launch.argv = vec!["must-not-start-this-command.exe".into()];
    let mut mux = Multiplexer::new((), (100, 30), cwd.clone(), "old".into());
    for split in [Some((0, Direction::Right)), None] {
        let reservation = mux.reserve_pane();
        mux.place_pane_at(
            reservation,
            (),
            cwd.clone(),
            PaneProgram::SshPlaceholder,
            split,
        )
        .unwrap();
    }
    let layout = mux
        .snapshot((mux.tab_for_pane(selected).unwrap(), selected), |_, _| ())
        .validate()
        .unwrap();
    Some(
        harness
            .server
            .create(NAME.into(), launch, Some(layout))
            .unwrap(),
    )
}

#[test]
fn relative_tab_uses_the_senders_selection_and_requires_the_current_layout() {
    let h = Harness::new();
    let mut a = restore(&h, 0);
    let mut b = None;
    h.ok(&mut b, Request::Attach { name: NAME.into() });
    let layout = h.snapshot(&mut a).layout_revision;

    // A moved last, but B still starts from the first tab.
    h.command(&mut a, Some(layout), Command::RelativeTab(1));
    assert_eq!(h.snapshot(&mut a).active, 2);
    assert_eq!(h.snapshot(&mut b).active, 0);
    h.command(&mut b, Some(layout), Command::RelativeTab(1));
    assert_eq!(h.snapshot(&mut b).active, 2);

    h.command(
        &mut a,
        None,
        Command::Resize {
            grid: (70, 20),
            cell_px: (9, 18),
        },
    );
    let stale = h.server.request(
        &mut b,
        Request::Command {
            layout: Some(layout),
            command: Command::RelativeTab(-1),
        },
        std::process::id(),
    );
    assert!(matches!(stale, Err(err) if err.to_string().contains("layout has changed")));
    let current = h.snapshot(&mut b);
    assert_eq!(current.active, 2);
    h.command(
        &mut b,
        Some(current.layout_revision),
        Command::RelativeTab(-1),
    );
    assert_eq!(h.snapshot(&mut b).active, 0);
    assert_eq!(h.snapshot(&mut a).active, 2);
}

#[test]
fn dormant_layout_round_trips_without_frames_and_repairs_independent_views() {
    let h = Harness::new();
    let mut a = restore(&h, 0);
    let mut b = None;
    h.ok(&mut b, Request::Attach { name: NAME.into() });
    assert!(!h.server.get(NAME).unwrap().output_ready());
    let initial = h.snapshot(&mut a);
    let layout = initial.layout_revision;
    assert_eq!(
        (initial.active, initial.tabs, initial.grid),
        (0, 2, (80, 24))
    );
    for codec in [WireCodec::Json, WireCodec::Binary] {
        let mut bytes = Vec::new();
        wire::write_with(&mut bytes, &initial, codec).unwrap();
        let decoded: Snapshot = wire::read_with(&mut &bytes[..], codec).unwrap();
        assert!(decoded.panes.is_empty());
        let mut positions: Vec<_> = decoded.dormant.iter().map(|p| (p.id, p.rect)).collect();
        positions.sort();
        // Column 39 is the divider.
        assert_eq!(positions, [(0, [0, 0, 39, 24]), (1, [40, 0, 40, 24])]);
    }
    let session = h.server.get(NAME).unwrap();
    let ControlReply::Panes { panes } = session.control(Control::Panes {}).unwrap() else {
        panic!()
    };
    assert_eq!(panes.len(), 3);
    // No command from the saved workspace or caller is advertised as running.
    assert_eq!(panes.iter().find(|p| p.pane_id == 0).unwrap().program, "");
    assert!(initial.labels[0].program.is_empty());
    assert!(initial.labels[1].ssh_host.is_none());
    assert!(
        panes
            .iter()
            .any(|p| p.pane_id == 2 && p.rect == [0, 0, 80, 24])
    );
    h.command(
        &mut a,
        None,
        Command::Input {
            pane: 0,
            input: Input::Focus(true),
            follow_selection: false,
        },
    );
    assert!(matches!(
        session
            .control(Control::Focus {
                pane_id: 0,
                direction: Direction::Right
            })
            .unwrap(),
        ControlReply::Focused { moved: true }
    ));
    assert_eq!(h.snapshot(&mut a).active, 1);
    assert_eq!(h.snapshot(&mut b).active, 0);
    h.command(&mut b, Some(layout), Command::FocusTab(1));
    assert_eq!(h.snapshot(&mut b).active, 2);
    assert!(matches!(
        session
            .control(Control::Resize {
                pane_id: 1,
                direction: Direction::Left,
                cells: 4
            })
            .unwrap(),
        ControlReply::Resized { resized: true }
    ));
    let resized = h.snapshot(&mut a);
    assert_eq!(
        resized.dormant.iter().find(|p| p.id == 1).unwrap().rect,
        [36, 0, 44, 24]
    );
    h.command(
        &mut a,
        Some(resized.layout_revision),
        Command::AdjustPane {
            pane: 0,
            direction: Direction::Right,
            cells: 4,
        },
    );
    let dragged = h.snapshot(&mut a);
    assert_eq!(
        dragged.dormant.iter().find(|p| p.id == 1).unwrap().rect,
        [40, 0, 40, 24]
    );
    h.command(&mut a, Some(dragged.layout_revision), Command::ClosePane(1));
    let single = h.snapshot(&mut a);
    assert_eq!(single.active, 0);
    assert_eq!(single.dormant[0].rect, [0, 0, 80, 24]);
    assert_eq!(h.snapshot(&mut b).active, 2);
    h.command(
        &mut b,
        Some(single.layout_revision),
        Command::CloseTab { pane: 2 },
    );
    let repaired = h.snapshot(&mut b);
    assert_eq!((repaired.active, repaired.tabs), (0, 1));
    h.command(
        &mut a,
        Some(repaired.layout_revision),
        Command::ClosePane(0),
    );
    assert!(h.server.get(NAME).is_err());
}

#[test]
fn split_runs_only_the_new_child_and_its_exit_preserves_the_dormant_parent() {
    let h = Harness::new();
    let mut view = restore(&h, 0);
    let layout = h.snapshot(&mut view).layout_revision;
    h.command(&mut view, Some(layout), Command::Split(Direction::Below));
    let child = h.wait(&mut view, ready_pid);
    let mixed = h.snapshot(&mut view);
    assert_eq!(
        (mixed.active, mixed.panes.len(), mixed.dormant.len()),
        (3, 1, 2)
    );
    assert_eq!(mixed.panes[0].id, 3);
    let layout = mixed.layout_revision;
    h.command(&mut view, Some(layout), Command::FocusPane(0));
    for input in [
        Input::Paste("discard".into()),
        Input::Text("discard".into()),
        physical_q(KeyAction::Press),
    ] {
        h.command(
            &mut view,
            None,
            Command::Input {
                pane: 3,
                input,
                follow_selection: true,
            },
        );
    }
    // The window still shows the old child (3) until the focus change
    // arrives. Its repeat must not type a "q" into that child.
    h.command(
        &mut view,
        None,
        Command::Input {
            pane: 3,
            input: physical_q(KeyAction::Repeat),
            follow_selection: false,
        },
    );
    let a = view.as_ref().unwrap();
    a.session
        .scroll(
            a.id,
            layout,
            WheelScroll {
                pane: 0,
                rows: 1.0,
                shift: false,
                serial: Some(42),
            },
        )
        .unwrap();
    let waiting = h.snapshot(&mut view);
    let ack = waiting.scroll_ack.unwrap();
    assert_eq!((ack.serial, ack.moved), (42, false));
    assert_eq!(waiting.active, 0);
    h.command(&mut view, Some(layout), Command::FocusPane(3));
    h.command(
        &mut view,
        None,
        Command::Input {
            pane: 3,
            input: physical_q(KeyAction::Release),
            follow_selection: false,
        },
    );
    assert_eq!(h.wait(&mut view, ready_pid), child);
    h.enter_line(&mut view, 3, "kept");
    h.wait(&mut view, |s| {
        let lines = screen(s);
        let ack = lines
            .iter()
            .find(|line| line.starts_with("ACK[") && line.ends_with(']'))?;
        assert_eq!(ack, "ACK[kept]");
        Some(())
    });
    h.enter_line(&mut view, 3, "REPORT_KEYS");
    h.wait(&mut view, |s| {
        screen(s)
            .iter()
            .any(|l| l == "ACK[REPORT_KEYS]")
            .then_some(())
    });
    // A lost release can leave the original child holding Q when a
    // second press is routed to the dormant selection.
    for (action, follow_selection) in [
        (KeyAction::Press, false),
        (KeyAction::Press, true),
        (KeyAction::Repeat, false),
        (KeyAction::Release, false),
    ] {
        if follow_selection {
            h.command(&mut view, Some(layout), Command::FocusPane(0));
        }
        h.command(
            &mut view,
            None,
            Command::Input {
                pane: 3,
                input: physical_q(action),
                follow_selection,
            },
        );
    }
    h.command(&mut view, Some(layout), Command::FocusPane(3));
    h.command(
        &mut view,
        None,
        Command::Input {
            pane: 3,
            follow_selection: false,
            input: Input::Text("once\r".into()),
        },
    );
    h.wait(&mut view, |s| {
        let lines = screen(s);
        let ack = lines.iter().find(|line| line.ends_with("once]"))?;
        // Exactly one Q press and its release, with no repeat.
        assert_eq!(ack, "ACK[^[113u^[113;1:3uonce]");
        Some(())
    });
    h.enter_line(&mut view, 3, "QUIT");
    h.wait(&mut view, |s| {
        (s.panes.is_empty() && s.active == 0 && s.dormant.len() == 2).then_some(())
    });
    assert!(!h.server.get(NAME).unwrap().output_ready());
    drop(view);
    let mut next = None;
    h.ok(&mut next, Request::Attach { name: NAME.into() });
    let restored = h.snapshot(&mut next);
    assert_eq!(
        (restored.active, restored.dormant.len(), restored.tabs),
        (0, 2, 2)
    );
}

#[test]
fn splitting_uses_a_restored_directory_distinct_from_the_recovery_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("sub")).unwrap();
    let h = Harness::new();
    let view = restore_in(&h, 0, root.path().to_owned());
    let session = &view.as_ref().unwrap().session;
    for (cwd, expected) in [
        (None, root.path().to_owned()),
        (Some("sub".into()), root.path().join("sub")),
    ] {
        let ControlReply::Created { pane_id, .. } = session
            .control(Control::Split {
                select: false,
                pane_id: 0,
                direction: Direction::Below,
                cwd,
                argv: Vec::new(),
            })
            .unwrap()
        else {
            panic!()
        };
        let ControlReply::Panes { panes } = session.control(Control::Panes {}).unwrap() else {
            panic!()
        };
        let pane = panes.iter().find(|p| p.pane_id == pane_id).unwrap();
        assert_eq!(PathBuf::from(&pane.cwd), expected);
    }
    session.close().unwrap();
}

#[test]
fn dormant_selection_reports_focus_out_and_an_orphan_repeat_stays_silent() {
    let h = Harness::new();
    let mut view = restore(&h, 0);
    let layout = h.snapshot(&mut view).layout_revision;
    h.command(&mut view, Some(layout), Command::Split(Direction::Below));
    h.wait(&mut view, ready_pid);
    let mixed = h.snapshot(&mut view);
    let pane = mixed.active;
    h.command(
        &mut view,
        None,
        Command::Input {
            pane,
            follow_selection: false,
            input: Input::Focus(true),
        },
    );
    h.enter_line(&mut view, pane, "REPORT_FOCUS");
    h.wait(&mut view, |s| {
        screen(s)
            .iter()
            .any(|l| l == "ACK[REPORT_FOCUS]")
            .then_some(())
    });
    // While another window still has focus, switching away and back
    // must not notify the child. Only the last departure reports focus out.
    let mut other = None;
    h.ok(&mut other, Request::Attach { name: NAME.into() });
    assert_eq!(h.snapshot(&mut other).active, pane);
    h.command(
        &mut other,
        None,
        Command::Input {
            pane,
            follow_selection: false,
            input: Input::Focus(true),
        },
    );
    for target in [0, pane] {
        h.command(
            &mut other,
            Some(mixed.layout_revision),
            Command::FocusPane(target),
        );
    }
    h.command(
        &mut other,
        Some(mixed.layout_revision),
        Command::FocusPane(0),
    );
    h.enter_line(&mut view, pane, "shared");
    h.wait(&mut view, |s| {
        let lines = screen(s);
        let ack = lines.iter().find(|line| line.ends_with("shared]"))?;
        assert_eq!(ack, "ACK[shared]");
        Some(())
    });
    for target in [0, pane] {
        h.command(
            &mut view,
            Some(mixed.layout_revision),
            Command::FocusPane(target),
        );
    }
    h.command(
        &mut view,
        None,
        Command::Input {
            pane,
            follow_selection: false,
            input: physical_q(KeyAction::Repeat),
        },
    );
    h.enter_line(&mut view, pane, "done");
    h.wait(&mut view, |s| {
        let lines = screen(s);
        let ack = lines.iter().find(|line| line.ends_with("done]"))?;
        assert_eq!(ack, "ACK[^[O^[Idone]");
        Some(())
    });
}

#[test]
fn missing_dormant_directory_only_falls_back_for_implicit_working_directories() {
    let h = Harness::new();
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("gone");
    let mut view = restore_in(&h, 0, missing.clone());
    let session = h.server.get(NAME).unwrap();
    let split = |cwd| {
        session.control(Control::Split {
            select: false,
            pane_id: 0,
            direction: Direction::Right,
            cwd,
            argv: Vec::new(),
        })
    };
    assert!(split(Some(missing.to_string_lossy().into_owned())).is_err());
    assert!(split(Some(".".into())).is_err());
    let ControlReply::Created { pane_id, .. } = split(None).unwrap() else {
        panic!()
    };
    let mixed = h.snapshot(&mut view);
    assert_eq!(mixed.active, 0);
    let layout = mixed.layout_revision;
    assert!(screen(mixed).is_empty());
    h.command(&mut view, Some(layout), Command::NewTab);
    assert!(h.wait(&mut view, ready_pid) > 0);
    let tab = h.snapshot(&mut view);
    assert_eq!(tab.tabs, 3);
    let ControlReply::Panes { panes } = session.control(Control::Panes {}).unwrap() else {
        panic!()
    };
    for id in [pane_id, tab.active] {
        let pane = panes.iter().find(|p| p.pane_id == id).unwrap();
        assert_eq!(PathBuf::from(&pane.cwd), std::env::current_dir().unwrap());
    }
}

#[test]
fn running_panes_keep_the_original_error_when_their_start_directory_disappears() {
    let h = Harness::new();
    let mut view = restore(&h, 0);
    let start = tempfile::tempdir().unwrap();
    let session = h.server.get(NAME).unwrap();
    let ControlReply::Created { pane_id, .. } = session
        .control(Control::Split {
            select: false,
            pane_id: 0,
            direction: Direction::Below,
            cwd: Some(start.path().to_string_lossy().into_owned()),
            argv: Vec::new(),
        })
        .unwrap()
    else {
        panic!()
    };
    let layout = h.snapshot(&mut view).layout_revision;
    h.command(&mut view, Some(layout), Command::FocusPane(pane_id));
    h.wait(&mut view, ready_pid);
    h.enter_line(&mut view, pane_id, "LEAVE_DIR");
    h.wait(&mut view, |s| {
        screen(s)
            .iter()
            .any(|l| l == "ACK[LEAVE_DIR]")
            .then_some(())
    });
    start.close().unwrap();
    let result = session.control(Control::Split {
        select: false,
        pane_id,
        direction: Direction::Right,
        cwd: None,
        argv: Vec::new(),
    });
    assert!(matches!(result, Err(err) if err.to_string().starts_with("directory not found:")));
    assert_eq!(h.snapshot(&mut view).panes.len(), 1);
}

#[test]
fn restored_ssh_placeholder_resizes_and_splits_into_a_local_shell() {
    let h = Harness::new();
    let mut view = restore(&h, 2);
    let initial = h.snapshot(&mut view);
    assert_eq!((initial.tab, initial.active), (1, 2));
    h.command(
        &mut view,
        None,
        Command::Resize {
            grid: (96, 32),
            cell_px: (8, 16),
        },
    );
    let snapshot = h.snapshot(&mut view);
    assert_eq!(snapshot.dormant[0].rect, [0, 0, 96, 32]);
    let owner = view.as_ref().unwrap();
    let ControlReply::Created { pane_id, .. } = owner
        .session
        .control(Control::Split {
            select: false,
            pane_id: 2,
            direction: Direction::Right,
            cwd: None,
            argv: Vec::new(),
        })
        .unwrap()
    else {
        panic!()
    };
    let mixed = h.snapshot(&mut view);
    assert_eq!(
        (mixed.active, mixed.dormant.len(), mixed.panes.len()),
        (2, 1, 1)
    );
    h.command(
        &mut view,
        Some(mixed.layout_revision),
        Command::FocusPane(pane_id),
    );
    assert!(h.wait(&mut view, ready_pid) > 0);
    h.command(
        &mut view,
        Some(mixed.layout_revision),
        Command::CloseTab { pane: 2 },
    );
    let next = h.snapshot(&mut view);
    assert!(next.panes.is_empty());
    assert_eq!((next.tabs, next.dormant.len()), (1, 2));
}

#[test]
fn dormant_mouse_copy_and_drag_requests_never_require_a_terminal() {
    use laztty_core::{
        DndEvent, DndInput, KittyDropPosition, KittyDropStatus, MouseButton, MouseEvent,
        MousePixels,
    };
    let h = Harness::new();
    let mut view = restore(&h, 0);
    let layout = Some(h.snapshot(&mut view).layout_revision);
    for command in [
        Command::CopyOutput {
            pane: 0,
            col: 0,
            row: 0,
            scroll_offset: 0,
            screen_revision: 1,
        },
        Command::Input {
            pane: 0,
            follow_selection: false,
            input: Input::Mouse {
                event: MouseEvent::Press(MouseButton::Left),
                col: 0,
                row: 0,
                mods: Modifiers::default(),
                pixels: MousePixels {
                    x: 0,
                    y: 0,
                    cell_width: 9,
                    cell_height: 18,
                },
            },
        },
        Command::KittyDnd {
            pane: 0,
            input: DndInput::Hover {
                hover: 9,
                position: KittyDropPosition {
                    col: 0,
                    row: 0,
                    x: 0,
                    y: 0,
                },
                mimes: vec![],
                operations: 1,
            },
            fallback_paths: vec![],
        },
    ] {
        h.command(&mut view, layout, command);
    }
    let a = view.as_ref().unwrap();
    let replies = a.session.take_dnd(a.id);
    assert_eq!(replies.len(), 1);
    assert!(matches!(
        replies[0].event,
        DndEvent::DropStatus {
            hover: 9,
            status: KittyDropStatus::Reject
        }
    ));
}

/// Driven by the desktop harness in a dedicated libtest process. The server
/// and window exchange real window requests over a private one-shot pipe.
#[test]
#[ignore = "run with tools/check_dormant_window_windows.py on an interactive desktop"]
fn dormant_window_fixture() -> Result<()> {
    let Some(config) = std::env::var_os("LAZTTY_DORMANT_TEST_CONFIG") else {
        eprintln!("run with tools/check_dormant_window_windows.py on an interactive desktop");
        return Ok(());
    };
    let config = config
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid test config path"))?;
    let options = crate::options::Options::parse(["--config-file".into(), config].into_iter())?
        .context("missing window options")?;
    let mut h = Harness::new();
    if let Some(root) = std::env::var_os("LAZTTY_DORMANT_TEST_STORE") {
        h.server.store = Some(super::super::persistence::Store::isolated(root.into())?);
    }
    drop(restore(&h, 0));
    let (mut server_pipe, pipe) = session_pipe::tests::window_test_pair();
    let server = Arc::new(h.server);
    let output = Arc::downgrade(&server);
    thread::spawn(move || {
        for wake in h.ready {
            let Some(server) = output.upgrade() else {
                break;
            };
            server.output_ready(&wake);
        }
    });
    let listener = server.clone();
    thread::spawn(move || {
        listener.serve(
            &mut server_pipe,
            Scope::Logon,
            Access::Owner,
            std::process::id(),
        )
    });
    let mut client =
        crate::session_client::SessionClient::from_local_pipe(pipe, Scope::Logon, "test")?;
    client.execute(Request::Attach { name: NAME.into() })?;
    let session = server.get(NAME)?;
    let result = crate::host::run(options, client);
    session.close()?;
    result
}
