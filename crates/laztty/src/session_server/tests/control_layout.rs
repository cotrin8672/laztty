use super::*;
use crate::session_wire::{Control, ControlReply};
use laztty_session::Direction::{Left, Right};

fn control(h: &Harness, operation: Control) -> ControlReply {
    let request = Request::Control {
        name: NAME.into(),
        session_id: None,
        operation,
    };
    match h
        .server
        .request(&mut None, request, std::process::id())
        .unwrap()
    {
        Reply::Controlled(result) => result,
        _ => panic!("expected control result"),
    }
}

fn gui(h: &Harness, view: &mut Option<Attachment>, command: Command) {
    let layout = h.snapshot(view).layout_revision;
    h.command(view, Some(layout), command);
}

fn layout(h: &Harness) -> serde_json::Value {
    serde_json::to_value(control(h, Control::Panes {})).unwrap()
}

#[test]
fn gui_and_detached_control_apply_the_same_pane_operations() {
    let (a, b) = (Harness::new(), Harness::new());
    let (mut gui_view, mut control_view) = (None, None);
    for (h, view) in [(&a, &mut gui_view), (&b, &mut control_view)] {
        h.ok(
            view,
            Request::Create {
                name: NAME.into(),
                launch: fixture(),
            },
        );
        h.wait(view, ready_pid);
    }
    let start = a.snapshot(&mut gui_view).active;
    gui(&a, &mut gui_view, Command::Split(Right));
    let ControlReply::Created { pane_id: split, .. } = control(
        &b,
        Control::Split {
            select: false,
            pane_id: start,
            direction: Right,
            cwd: None,
            argv: vec![],
        },
    ) else {
        panic!("split did not create a pane")
    };
    let split_layout = layout(&a);
    assert_ne!(start, split);
    assert_eq!(split_layout, layout(&b));

    let rejected = b.server.request(
        &mut None,
        Request::Control {
            name: NAME.into(),
            session_id: None,
            operation: Control::NewTab {
                source_pane: Some(start),
                select: true,
                ssh_host: None,
                cwd: None,
                argv: vec![],
            },
        },
        std::process::id(),
    );
    assert!(rejected.is_err());
    assert_eq!(layout(&b), split_layout);

    // Check the real Control handler's decoded byte bound without feeding
    // a large payload into the child. A nonexistent pane proves whether
    // validation reached target lookup, and avoids a timing-based PTY test.
    let missing = u64::MAX;
    let exact = "界".repeat((256 * 1024) / 3) + "x";
    assert_eq!(exact.len(), 256 * 1024);
    for (operation, expected) in [
        (
            Control::SendText {
                pane_id: missing,
                text: exact.clone(),
            },
            format!("pane {missing} is unavailable"),
        ),
        (
            Control::SendText {
                pane_id: missing,
                text: exact + "x",
            },
            "text exceeds 256 KiB".into(),
        ),
        (
            Control::NewTab {
                source_pane: Some(missing),
                select: true,
                ssh_host: None,
                cwd: None,
                argv: vec![],
            },
            format!("pane {missing} is unavailable"),
        ),
    ] {
        let error = b
            .server
            .request(
                &mut None,
                Request::Control {
                    name: NAME.into(),
                    session_id: None,
                    operation,
                },
                std::process::id(),
            )
            .err()
            .expect("request should be rejected");
        assert_eq!(error.to_string(), expected);
    }
    assert_eq!(layout(&b), split_layout);

    // CLI split doesn't navigate an attached GUI. Give both paths the same focused source.
    for (h, view) in [(&a, &mut gui_view), (&b, &mut control_view)] {
        gui(h, view, Command::FocusPane(start));
        h.command(
            view,
            None,
            Command::Input {
                pane: start,
                input: Input::Focus(true),
                follow_selection: false,
            },
        );
    }
    gui(&a, &mut gui_view, Command::FocusDirection(Right));
    assert!(matches!(
        control(
            &b,
            Control::Focus {
                pane_id: start,
                direction: Right
            }
        ),
        ControlReply::Focused { moved: true }
    ));
    assert_eq!(a.snapshot(&mut gui_view).active, split);
    assert_eq!(b.snapshot(&mut control_view).active, split);

    gui(
        &a,
        &mut gui_view,
        Command::Adjust {
            direction: Left,
            cells: 3,
        },
    );
    assert!(matches!(
        control(
            &b,
            Control::Resize {
                pane_id: split,
                direction: Left,
                cells: 3
            }
        ),
        ControlReply::Resized { resized: true }
    ));
    let resized = layout(&a);
    assert_ne!(split_layout, resized);
    assert_eq!(resized, layout(&b));

    gui(&a, &mut gui_view, Command::NewTab);
    let ControlReply::Created {
        pane_id: new_tab, ..
    } = control(
        &b,
        Control::NewTab {
            source_pane: Some(split),
            select: true,
            ssh_host: None,
            cwd: None,
            argv: vec![],
        },
    )
    else {
        panic!("new tab not created")
    };
    assert_eq!(b.snapshot(&mut control_view).active, new_tab);
    assert_eq!(a.snapshot(&mut gui_view).active, new_tab);
    assert_eq!(layout(&a), layout(&b));
    assert_eq!(a.snapshot(&mut gui_view).tabs, 2);
    for (h, view) in [(&a, &mut gui_view), (&b, &mut control_view)] {
        h.ok(view, Request::Close { name: NAME.into() });
    }
}
