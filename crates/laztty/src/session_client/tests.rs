use super::*;
use crate::session_wire::{Input, PaneEvent};
use laztty_terminal_api::ShellEvent;
use std::net::{Shutdown, TcpListener, TcpStream};

const TIMEOUT: Duration = Duration::from_secs(5);

mod cell_deltas;
mod resume;

fn write_reply(server: &mut TcpStream, reply: &impl serde::Serialize) -> Result<()> {
    wire::write_window(
        &Mutex::new(server),
        WireCodec::Json,
        wire::Lane::View,
        reply,
    )
}

impl SessionClient {
    pub(crate) fn test_window_on_pipe(
        pipe: session_pipe::Pipe,
        scope: Option<Scope>,
        name: &str,
    ) -> (WindowConnection, mpsc::Receiver<()>) {
        let mut client = Self::handshake(
            pipe.clone(),
            pipe.clone(),
            move || pipe.cancel(),
            Some("test"),
            scope,
        )
        .unwrap();
        client
            .execute(Request::Attach { name: name.into() })
            .unwrap();
        start_window(client)
    }
}

fn start_window(client: SessionClient) -> (WindowConnection, mpsc::Receiver<()>) {
    let (wake, ready) = mpsc::channel();
    let window = client
        .start(
            move || {
                let _ = wake.send(());
            },
            None,
        )
        .unwrap();
    (window, ready)
}

fn connected_streams() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    for stream in [&peer, &server] {
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    }
    (peer, server)
}

fn negotiate(scope: Option<Scope>, features: Vec<String>) -> (SessionClient, TcpStream) {
    let (peer, mut server) = connected_streams();
    wire::write(
        &mut server,
        &Reply::Hello {
            version: wire::VERSION,
            build: "test".into(),
            instance: "instance".into(),
            server_pid: 1,
            features,
        },
    )
    .unwrap();
    let client =
        SessionClient::handshake(peer.try_clone().unwrap(), peer, || {}, Some("test"), scope)
            .unwrap();
    let Request::Hello {
        workspace_recovery,
        program_resume,
        ..
    } = wire::read(&mut server).unwrap()
    else {
        panic!("expected Hello");
    };
    assert_eq!(workspace_recovery, scope == Some(Scope::Logon));
    assert_eq!(program_resume, scope == Some(Scope::Logon));
    (client, server)
}

#[test]
fn workspace_recovery_requires_both_local_logon_and_server_support() {
    for (scope, offered, allowed) in [
        (Some(Scope::Logon), true, true),
        (Some(Scope::Logon), false, false),
        (Some(Scope::SshShare), true, false),
        (None, true, false),
    ] {
        let features = if offered {
            vec![
                wire::FEATURE_WORKSPACE_RECOVERY.into(),
                wire::FEATURE_PROGRAM_RESUME.into(),
            ]
        } else {
            Vec::new()
        };
        let (mut client, mut server) = negotiate(scope, features);
        assert_eq!(client.supports_program_resume(), allowed);
        if allowed {
            wire::write(&mut server, &Reply::Recoverable(Vec::new())).unwrap();
            assert!(matches!(
                client.request(Request::ListRecoverable),
                Ok(Reply::Recoverable(_))
            ));
            assert!(matches!(
                wire::read(&mut server).unwrap(),
                Request::ListRecoverable
            ));
        } else {
            // The rejected request must not consume the next ordinary reply.
            wire::write(&mut server, &Reply::Sessions(Vec::new())).unwrap();
            assert!(client.request(Request::ListRecoverable).is_err());
            assert!(matches!(
                client.request(Request::List),
                Ok(Reply::Sessions(_))
            ));
            assert!(matches!(wire::read(&mut server).unwrap(), Request::List));
        }
    }
}

fn resume_launch(program_resume: bool) -> wire::Launch {
    wire::Launch {
        argv: Vec::new(),
        program_resume,
        ssh_host: None,
        resume_rules: Vec::new(),
        default_command: vec!["pwsh".into()],
        cwd: r"C:\work".into(),
        env: Vec::new(),
        grid: (80, 24),
        cell_px: (9, 18),
        color: laztty_terminal_api::ColorOutput::Auto,
        kitty_graphics: Default::default(),
        style: None,
    }
}

#[test]
fn unavailable_storage_disables_only_new_local_program_launches() {
    let launch = || {
        let mut launch = resume_launch(true);
        launch.resume_rules.push(wire::ProgramRule {
            image: "C:/app.exe".into(),
            cwd_under: "C:/".into(),
            args: vec![],
        });
        launch
    };
    for scope in [Some(Scope::Logon), Some(Scope::SshShare), None] {
        let (mut client, mut server) =
            negotiate(scope, vec![wire::FEATURE_STORAGE_UNAVAILABLE.into()]);
        assert!(
            client
                .execute(Request::Recover {
                    target: wire::RecoveryTarget {
                        name: "saved".into(),
                        id: "id".into(),
                        generation: 1
                    },
                    launch: launch(),
                })
                .is_err()
        );
        for request in [
            Request::Create {
                name: "new".into(),
                launch: launch(),
            },
            Request::CreateAuto { launch: launch() },
        ] {
            if scope != Some(Scope::Logon) {
                assert!(client.execute(request).is_err());
                continue;
            }
            wire::write(&mut server, &Reply::Ok).unwrap();
            let auto = matches!(request, Request::CreateAuto { .. });
            client.execute(request).unwrap();
            let sent = wire::read(&mut server).unwrap();
            assert_eq!(matches!(sent, Request::CreateAuto { .. }), auto);
            let (Request::Create { launch, .. } | Request::CreateAuto { launch }) = sent else {
                panic!("expected a new session");
            };
            assert!(!launch.program_resume && launch.resume_rules.is_empty());
            assert_eq!(launch.default_command, ["pwsh"]);
        }
    }
}

#[test]
fn program_resume_requires_its_own_feature_before_create_or_recover_is_written() {
    for supported in [false, true] {
        let mut features = vec![wire::FEATURE_WORKSPACE_RECOVERY.into()];
        if supported {
            features.push(wire::FEATURE_PROGRAM_RESUME.into());
        }
        let (mut client, mut server) = negotiate(Some(Scope::Logon), features);
        for request in [
            Request::Create {
                name: "new".into(),
                launch: resume_launch(true),
            },
            Request::Recover {
                target: wire::RecoveryTarget {
                    name: "saved".into(),
                    id: "id".into(),
                    generation: 1,
                },
                launch: resume_launch(true),
            },
        ] {
            if supported {
                wire::write(&mut server, &Reply::Ok).unwrap();
                let expected = serde_json::to_value(&request).unwrap();
                client.execute(request).unwrap();
                assert_eq!(
                    wire::read::<serde_json::Value>(&mut server).unwrap(),
                    expected
                );
            } else {
                assert!(
                    client
                        .execute(request)
                        .unwrap_err()
                        .to_string()
                        .contains("program resume")
                );
            }
        }
        for layout in [None, Some(3)] {
            let decision = Request::Command {
                layout,
                command: Command::UseShell(7),
            };
            assert_eq!(
                check_program_resume(&decision, supported).is_ok(),
                layout.is_some() && supported
            );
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
        wire::write(&mut server, &Reply::Ok).unwrap();
        client
            .execute(Request::Create {
                name: "ordinary".into(),
                launch: resume_launch(false),
            })
            .unwrap();
        assert!(
            matches!(wire::read(&mut server).unwrap(), Request::Create { name, .. } if name == "ordinary")
        );
    }
}

#[test]
fn window_sends_ordered_input_before_a_withheld_view_and_stops_on_eof() {
    let (peer, mut server) = connected_streams();

    let (poll_seen, poll) = mpsc::sync_channel(1);
    let (clipboard_sent, sent) = mpsc::sync_channel(1);
    let (release, release_server) = mpsc::sync_channel(1);
    let mock = thread::spawn(move || {
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::Hello {
                version: wire::VERSION,
                ..
            }
        ));
        wire::write(
            &mut server,
            &Reply::Hello {
                version: wire::VERSION,
                build: "test".into(),
                instance: "window-client-test".into(),
                server_pid: 1,
                features: Vec::new(),
            },
        )
        .unwrap();
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::Attach { .. }
        ));
        wire::write(&mut server, &Reply::Ok).unwrap();
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::StartWindow
        ));
        wire::write(&mut server, &Reply::Ok).unwrap();
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::Poll { after: None }
        ));
        poll_seen.send(()).unwrap();

        // Keep the original Poll pending until focus and both inputs arrive.
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::WindowFocus {
                focused: true,
                epoch: 1,
                clipboard_transfer: true,
            }
        ));
        for expected in ["first", "second"] {
            let request = wire::read(&mut server).unwrap();
            assert!(matches!(request, Request::Command {
                layout: None,
                command: Command::Input {
                    pane: 7,
                    input: Input::Text(text),
                    follow_selection: false,
                },
            } if text == expected));
        }
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::PaneCommand {
                pane_id: 7,
                command: Command::NewTab
            }
        ));
        write_reply(
            &mut server,
            &WindowReply {
                link: None,
                dnd: Vec::new(),
                view: Reply::Unchanged,
                clipboard: Some(ClipboardWrite {
                    text: "osc52".into(),
                    epoch: 1,
                    part: None,
                }),
                copied: None,
                notice: None,
                clipboard_read: None,
                program_prompt: None,
            },
        )
        .unwrap();
        clipboard_sent.send(()).unwrap();
        release_server.recv_timeout(TIMEOUT).unwrap();
        server.shutdown(Shutdown::Both).unwrap();
    });

    let shutdown = peer.try_clone().unwrap();
    let mut client = SessionClient::from_stream(
        peer.try_clone().unwrap(),
        peer,
        move || {
            let _ = shutdown.shutdown(Shutdown::Both);
        },
        Some("test"),
    )
    .unwrap();
    assert!(client.watch_view(123).unwrap().is_none());
    client
        .execute(Request::Attach {
            name: "test".into(),
        })
        .unwrap();
    let (window, next) = start_window(client);
    poll.recv_timeout(TIMEOUT).unwrap();
    window.focus(true).unwrap();
    window.focus(true).unwrap();
    for text in ["first", "second"] {
        window
            .send(Command::Input {
                pane: 7,
                input: Input::Text(text.into()),
                follow_selection: false,
            })
            .unwrap();
    }
    window.send_from_pane(7, Command::NewTab).unwrap();
    sent.recv_timeout(TIMEOUT).unwrap();
    next.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(window.take_clipboard().as_deref(), Some("osc52"));
    assert!(window.take_clipboard().is_none());

    release.send(()).unwrap();
    next.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().unwrap().is_err());
    assert!(window.send(Command::TakeSize).is_err());
    mock.join().unwrap();
}

#[test]
fn coalesced_window_snapshots_keep_bounded_ordered_shell_events() {
    let (peer, mut server) = connected_streams();
    let shutdown = peer.try_clone().unwrap();
    let client = SessionClient {
        window_started: true,
        local_pipe: false,
        features: Vec::new(),
        codec: WireCodec::Json,
        reader: Box::new(peer.try_clone().unwrap()),
        writer: Box::new(peer),
        lifetime: ConnectionLifetime(Arc::new(Disconnect {
            stopped: AtomicBool::new(false),
            cancel: Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }),
        })),
    };
    let (window, ready) = start_window(client);

    let mut expected_after = None;
    let split = SHELL_EVENT_QUEUE_CAPACITY / 2;
    let event = |index: usize| {
        if index == split {
            ShellEvent::CommandFinished { exit_code: -42 }
        } else {
            ShellEvent::UserVarSet {
                name: "same-variable".into(),
                value: index.to_string(),
            }
        }
    };
    for (revision, events) in [(1, 0..split), (2, split..SHELL_EVENT_QUEUE_CAPACITY + 1)] {
        assert!(matches!(
            wire::read(&mut server).unwrap(),
            Request::Poll { after } if after == expected_after
        ));
        let snapshot = Snapshot {
            surfaces: Vec::new(),
            dormant: vec![],
            revision,
            layout_revision: revision,
            grid: (80, 24),
            active: 7,
            tab: 0,
            tabs: 1,
            labels: Vec::new(),
            panes: Vec::new(),
            scroll_ack: None,
            shell_events: events
                .map(|index| PaneEvent {
                    pane_id: 7,
                    event: event(index),
                })
                .collect(),
        };
        write_reply(
            &mut server,
            &WindowReply {
                link: None,
                dnd: Vec::new(),
                view: Reply::Snapshot(snapshot),
                clipboard: None,
                copied: None,
                notice: None,
                clipboard_read: None,
                program_prompt: None,
            },
        )
        .unwrap();
        ready.recv_timeout(TIMEOUT).unwrap();
        expected_after = Some(revision);
    }
    let WindowUpdate::Snapshot(latest) = window.take_update().unwrap().unwrap() else {
        panic!("expected the latest window snapshot");
    };
    assert_eq!(latest.revision, 2);
    assert_eq!(latest.shell_events.len(), SHELL_EVENT_QUEUE_CAPACITY);
    for (index, notification) in latest.shell_events.iter().enumerate() {
        assert_eq!(notification.pane_id, 7);
        assert_eq!(notification.event, event(index));
    }
}

fn attached_window(
    peer: TcpStream,
    server: &mut TcpStream,
) -> (WindowConnection, mpsc::Receiver<()>) {
    // Supply the v1 replies up front. The test still checks the client's
    // requests and exercises the same handshake path as an attachment.
    wire::write(
        server,
        &serde_json::json!({"Hello": {
            "version": wire::VERSION, "build": "test",
            "instance": "clipboard-client-test", "server_pid": 1
        }}),
    )
    .unwrap();
    let shutdown = peer.try_clone().unwrap();
    let mut client = SessionClient::from_stream(
        peer.try_clone().unwrap(),
        peer,
        move || {
            let _ = shutdown.shutdown(Shutdown::Both);
        },
        Some("test"),
    )
    .unwrap();
    assert!(matches!(wire::read(server).unwrap(), Request::Hello { .. }));
    wire::write(server, &Reply::Ok).unwrap();
    client.prepare_window().unwrap();
    assert!(matches!(wire::read(server).unwrap(), Request::StartWindow));
    start_window(client)
}

#[test]
fn large_clipboard_writes_and_read_replies_travel_in_ordered_parts() {
    use crate::session_wire::{ClipboardParts, ClipboardReadPrompt, clipboard_part};
    let (peer, mut server) = connected_streams();
    let (window, ready) = attached_window(peer, &mut server);
    window.focus(true).unwrap();
    // Answer each poll with one reply, skipping focus updates.
    let mut reply = |clipboard: Option<ClipboardWrite>, clipboard_read| {
        loop {
            match wire::read(&mut server).unwrap() {
                Request::Poll { .. } => break,
                Request::WindowFocus {
                    clipboard_transfer, ..
                } => assert!(clipboard_transfer),
                _ => panic!("unexpected request"),
            }
        }
        let message = serde_json::json!({
            "view": Reply::Unchanged,
            "clipboard": clipboard,
            "clipboard_read": clipboard_read,
        });
        write_reply(&mut server, &message).unwrap();
        ready.recv_timeout(TIMEOUT).unwrap();
    };
    let text = "日本語".repeat(wire::CLIPBOARD_PART_BYTES / 4);
    let write = |serial, offset| {
        let (part, slice) = clipboard_part(serial, &text, offset);
        Some(ClipboardWrite {
            epoch: 1,
            text: slice.to_owned(),
            part,
        })
    };
    let (_, first) = clipboard_part(1, &text, 0);
    reply(write(1, 0), None);
    assert!(window.take_clipboard().is_none(), "only part of the text");
    // A part of a different text is an error; the incomplete text is dropped.
    reply(write(2, first.len()), None);
    reply(write(1, first.len()), None);
    assert!(window.take_clipboard().is_none());
    let mut offset = 0;
    while offset < text.len() {
        let (_, slice) = clipboard_part(3, &text, offset);
        reply(write(3, offset), None);
        offset += slice.len();
    }
    assert_eq!(window.take_clipboard().as_deref(), Some(text.as_str()));

    let prompt = ClipboardReadPrompt { id: 9, pane: 7 };
    reply(None, Some(prompt));
    assert_eq!(window.take_clipboard_read(), Some(prompt));
    assert_eq!(window.take_clipboard_read(), None);
    window.answer_clipboard_read(9, Some(text.clone()));
    let mut parts = ClipboardParts::default();
    let received = loop {
        match wire::read(&mut server).unwrap() {
            Request::ClipboardReply {
                id: 9,
                text: Some(slice),
                part,
            } => {
                assert!(part.is_some() && slice.len() <= wire::CLIPBOARD_PART_BYTES);
                if let Some(whole) = parts.accept(part, slice) {
                    break whole;
                }
            }
            Request::Poll { .. } | Request::WindowFocus { .. } => {}
            _ => panic!("unexpected request"),
        }
    };
    assert_eq!(received, text);
    window.answer_clipboard_read(10, None);
    loop {
        match wire::read(&mut server).unwrap() {
            Request::ClipboardReply {
                id: 10,
                text: None,
                part: None,
            } => break,
            Request::Poll { .. } | Request::WindowFocus { .. } => {}
            _ => panic!("unexpected request"),
        }
    }
}

#[test]
fn selection_stays_pending_until_a_poll_written_after_it_replies() {
    let (peer, mut server) = connected_streams();
    let shutdown = peer.try_clone().unwrap();
    let client = SessionClient {
        window_started: true,
        local_pipe: false,
        features: Vec::new(),
        codec: WireCodec::Json,
        reader: Box::new(peer.try_clone().unwrap()),
        writer: Box::new(peer),
        lifetime: ConnectionLifetime(Arc::new(Disconnect {
            stopped: AtomicBool::new(false),
            cancel: Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }),
        })),
    };
    let (window, ready) = start_window(client);
    let snapshot = |revision| Snapshot {
        surfaces: Vec::new(),
        dormant: vec![],
        revision,
        layout_revision: 1,
        grid: (80, 24),
        active: 7,
        tab: 0,
        tabs: 2,
        labels: Vec::new(),
        panes: Vec::new(),
        scroll_ack: None,
        shell_events: Vec::new(),
    };
    let reply = |view| WindowReply {
        link: None,
        dnd: Vec::new(),
        view,
        clipboard: None,
        clipboard_read: None,
        program_prompt: None,
        copied: None,
        notice: Some("reply".into()),
    };

    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: None }
    ));
    assert!(!window.selection_pending());
    window.send(Command::FocusTab(0)).unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Command {
            command: Command::FocusTab(0),
            ..
        }
    ));
    // This view was requested before the switch.
    write_reply(&mut server, &reply(Reply::Snapshot(snapshot(1)))).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().unwrap().is_ok());
    assert!(window.selection_pending());

    // A pending snapshot from a later poll ends it once the window takes it.
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: Some(1) }
    ));
    write_reply(&mut server, &reply(Reply::Snapshot(snapshot(2)))).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.selection_pending());
    assert!(window.take_update().unwrap().is_ok());
    assert!(!window.selection_pending());

    // An unchanged view also confirms a rejected selection change. Answer the
    // poll already written so the next one follows the command.
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: Some(2) }
    ));
    window
        .send(Command::FocusDirection(laztty_session::Direction::Left))
        .unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Command {
            command: Command::FocusDirection(_),
            ..
        }
    ));
    write_reply(&mut server, &reply(Reply::Unchanged)).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: Some(2) }
    ));
    write_reply(&mut server, &reply(Reply::Unchanged)).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().is_none());
    assert!(!window.selection_pending());
}

#[test]
fn stalled_gui_limits_assets_without_losing_the_session_or_resync() {
    use wire::{PagePush, WindowPush};
    let mut state = WindowState {
        push_bytes: 96 << 20,
        ..Default::default()
    };
    let push = |action| WindowPush {
        pane: 1,
        id: 2,
        generation: 3,
        action,
    };
    state
        .queue_webview(push(PagePush::Asset {
            request: 7,
            status: 200,
            mime: "image/png".into(),
            bytes: vec![1, 2],
        }))
        .unwrap();
    assert!(state.queue_webview(push(PagePush::Resync)).unwrap());
    assert!(!state.take_event_gap());
    assert!(matches!(state.pushes.pop_front().unwrap().action,
        PagePush::Asset{request:7,status:503,bytes,..} if bytes.is_empty()));
    assert!(state.take_event_gap());
    assert!(!state.take_event_gap());
}

#[test]
fn stalled_window_coalesces_event_loss_and_preserves_replies() {
    use wire::{PagePush, WindowPush};
    let mut state = WindowState::default();
    let push = |action| WindowPush {
        pane: 1,
        id: 2,
        generation: 3,
        action,
    };
    let event = || {
        push(PagePush::Event {
            event: "changed".into(),
            payload: serde_json::Value::Null,
        })
    };
    for _ in 0..1024 {
        state.queue_webview(event()).unwrap();
    }
    assert_eq!(state.pushes.len(), 256);
    assert!(!state.take_event_gap());
    state
        .queue_webview(push(PagePush::Reply {
            page_req: "o1".into(),
            outcome: Ok(serde_json::Value::Null),
        }))
        .unwrap();
    assert!(matches!(
        state.pushes.back().unwrap().action,
        PagePush::Reply { .. }
    ));
    assert!(!state.needs_page_drain());
    for _ in 0..128 {
        state
            .queue_webview(push(PagePush::Navigate(laztty_surface::Navigation::Back)))
            .unwrap();
    }
    assert!(state.needs_page_drain());
    while let Some(item) = state.pushes.pop_front() {
        state.push_bytes -= item.cost();
    }
    assert_eq!(state.push_bytes, 0);
    assert!(!state.needs_page_drain());
    assert!(state.take_event_gap());
    assert!(!state.take_event_gap());
    assert!(state.queue_webview(event()).unwrap());
    assert_eq!(state.pushes.len(), 1);
}

#[test]
fn full_input_queue_delivers_latest_focus_and_webview_consent_when_writes_resume() {
    let (peer, mut server) = connected_streams();
    let shutdown = peer.try_clone().unwrap();
    let (resume, paused) = mpsc::sync_channel(1);
    let client = SessionClient {
        window_started: false,
        local_pipe: false,
        features: Vec::new(),
        codec: WireCodec::Json,
        reader: Box::new(peer.try_clone().unwrap()),
        writer: Box::new(PausePollFlush {
            peer,
            start_written: false,
            resume: Some(paused),
        }),
        lifetime: ConnectionLifetime(Arc::new(Disconnect {
            stopped: AtomicBool::new(false),
            cancel: Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }),
        })),
    };
    let (window, ready) = start_window(client);

    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::StartWindow
    ));
    wire::write(&mut server, &Reply::Ok).unwrap();
    // Once the first poll is visible, flush holds the writer in place until
    // resume is signaled. Every queued command therefore occupies a slot.
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: None }
    ));
    for index in 0..INPUT_QUEUE_CAPACITY {
        window
            .send(Command::Input {
                pane: 7,
                input: Input::Text(index.to_string()),
                follow_selection: false,
            })
            .unwrap();
    }
    assert_eq!(
        window.send(Command::TakeSize).unwrap_err().to_string(),
        "session input queue is full"
    );
    window.enable_webviews().unwrap();
    for focused in [true, false, true, true] {
        window.focus(focused).unwrap();
    }
    // A modal's confirmation refreshes foreground even if the
    // queued boolean has already returned to its previous value.
    window.refresh_focus(true).unwrap();

    write_reply(
        &mut server,
        &WindowReply {
            link: None,
            dnd: Vec::new(),
            view: Reply::Unchanged,
            clipboard: Some(ClipboardWrite {
                epoch: 1,
                text: "old focus".into(),
                part: None,
            }),
            copied: None,
            notice: None,
            clipboard_read: None,
            program_prompt: None,
        },
    )
    .unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_clipboard().is_none());

    resume.send(()).unwrap();
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::WindowFocus {
            focused: true,
            epoch: 4,
            clipboard_transfer: true,
        }
    ));
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::EnableWebviews
    ));
    let mut index = 0;
    let mut polled = false;
    while index < INPUT_QUEUE_CAPACITY || !polled {
        match wire::read(&mut server).unwrap() {
            Request::Command {
                layout: None,
                command:
                    Command::Input {
                        pane: 7,
                        input: Input::Text(text),
                        follow_selection: false,
                    },
            } => {
                assert_eq!(text, index.to_string());
                index += 1;
            }
            Request::Poll { after: None } if !polled => polled = true,
            _ => panic!("unexpected request while draining the input queue"),
        }
    }
    assert_eq!(index, INPUT_QUEUE_CAPACITY);
}

struct PausePollFlush {
    peer: TcpStream,
    start_written: bool,
    resume: Option<mpsc::Receiver<()>>,
}

impl Write for PausePollFlush {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.peer.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.start_written
            && let Some(resume) = self.resume.take()
        {
            resume
                .recv_timeout(TIMEOUT)
                .map_err(std::io::Error::other)?;
        }
        self.start_written = true;
        self.peer.flush()
    }
}

#[test]
fn v2_handshake_upgrades_window_stream_to_binary_and_hydrates_cached_images() {
    use laztty_terminal_api::{Image, ImageLayer, ImagePlacement};
    use std::sync::Arc;

    let (peer, mut server) = connected_streams();
    let shutdown = peer.try_clone().unwrap();
    let rgba: Arc<[u8]> = Arc::from(vec![0xABu8; 32 * 32 * 4]);
    let mut frame = crate::session_frame::tests::frame();
    frame.images = vec![ImagePlacement {
        image: Image {
            id: 404,
            generation: 7,
            width: 32,
            height: 32,
            rgba: rgba.clone(),
        },
        layer: ImageLayer::BelowText,
        z: 0,
        col: 0,
        row: 0,
        offset: [0, 0],
        size: [32, 32],
        source: [0, 0, 32, 32],
    }];

    let expected_rgba = rgba.clone();
    let mock = thread::spawn(move || {
        let Request::Hello {
            version: wire::VERSION,
            binary_wire: true,
            ..
        } = wire::read(&mut server).unwrap()
        else {
            panic!("expected binary-capable hello");
        };
        wire::write(
            &mut server,
            &Reply::Hello {
                version: wire::VERSION,
                build: "test".into(),
                instance: "binary-client-test".into(),
                server_pid: 1,
                features: vec![wire::FEATURE_BINARY_WIRE.into()],
            },
        )
        .unwrap();
        assert!(matches!(
            wire::read_with(&mut server, WireCodec::Binary).unwrap(),
            Request::Attach { .. }
        ));
        wire::write_with(&mut server, &Reply::Ok, WireCodec::Binary).unwrap();
        assert!(matches!(
            wire::read_with(&mut server, WireCodec::Binary).unwrap(),
            Request::StartWindow
        ));
        wire::write_with(&mut server, &Reply::Ok, WireCodec::Binary).unwrap();

        let mut confirmed = crate::session_frame::WireImageMetaCache::default();
        assert!(matches!(
            wire::read_with(&mut server, WireCodec::Binary).unwrap(),
            Request::Poll { after: None }
        ));
        let mut budget = laztty_terminal_api::MAX_FRAME_IMAGE_BYTES;
        let mut sent_1 = Vec::new();
        let wf1 = crate::session_frame::WireFrame::encode_with_cache(
            &frame,
            &mut budget,
            None,
            Some(&confirmed),
            &mut sent_1,
        )
        .unwrap();
        assert_eq!(wf1.image_byte_count(), 32 * 32 * 4);
        let snap1 = Snapshot {
            surfaces: Vec::new(),
            dormant: vec![],
            revision: 10,
            layout_revision: 1,
            grid: (frame.cols, frame.rows),
            active: 1,
            tab: 0,
            tabs: 1,
            labels: Vec::new(),
            panes: vec![crate::session_wire::PaneFrame {
                id: 1,
                rect: [0, 0, frame.cols, frame.rows],
                frame: wf1,
                history_rows: 0,
                screen_revision: None,
            }],
            scroll_ack: None,
            shell_events: Vec::new(),
        };
        wire::write_window(
            &Mutex::new(&mut server),
            WireCodec::Binary,
            wire::Lane::View,
            &WindowReply {
                link: None,
                dnd: Vec::new(),
                view: Reply::Snapshot(snap1),
                clipboard: None,
                copied: None,
                notice: None,
                clipboard_read: None,
                program_prompt: None,
            },
        )
        .unwrap();

        // Client only advances `after = Some(10)` after resolving Frame 1's pixels.
        assert!(matches!(
            wire::read_with(&mut server, WireCodec::Binary).unwrap(),
            Request::Poll { after: Some(10) }
        ));
        confirmed.touch_or_confirm(&sent_1);

        let mut budget2 = laztty_terminal_api::MAX_FRAME_IMAGE_BYTES;
        let mut sent_2 = Vec::new();
        let wf2 = crate::session_frame::WireFrame::encode_with_cache(
            &frame,
            &mut budget2,
            None,
            Some(&confirmed),
            &mut sent_2,
        )
        .unwrap();
        assert_eq!(wf2.image_byte_count(), 0);
        let snap2 = Snapshot {
            surfaces: Vec::new(),
            dormant: vec![],
            revision: 11,
            layout_revision: 1,
            grid: (frame.cols, frame.rows),
            active: 1,
            tab: 0,
            tabs: 1,
            labels: Vec::new(),
            panes: vec![crate::session_wire::PaneFrame {
                id: 1,
                rect: [0, 0, frame.cols, frame.rows],
                frame: wf2,
                history_rows: 0,
                screen_revision: None,
            }],
            scroll_ack: None,
            shell_events: Vec::new(),
        };
        wire::write_window(
            &Mutex::new(&mut server),
            WireCodec::Binary,
            wire::Lane::View,
            &WindowReply {
                link: None,
                dnd: Vec::new(),
                view: Reply::Snapshot(snap2),
                clipboard: None,
                copied: None,
                notice: None,
                clipboard_read: None,
                program_prompt: None,
            },
        )
        .unwrap();

        assert!(matches!(
            wire::read_with(&mut server, WireCodec::Binary).unwrap(),
            Request::Poll { after: Some(11) }
        ));
        wire::write_window(
            &Mutex::new(&mut server),
            WireCodec::Binary,
            wire::Lane::View,
            &WindowReply {
                link: None,
                dnd: Vec::new(),
                view: Reply::Ended,
                clipboard: None,
                copied: None,
                notice: None,
                clipboard_read: None,
                program_prompt: None,
            },
        )
        .unwrap();
    });

    let mut client = SessionClient::from_stream(
        peer.try_clone().unwrap(),
        peer,
        move || {
            let _ = shutdown.shutdown(Shutdown::Both);
        },
        None,
    )
    .unwrap();
    assert_eq!(client.codec, WireCodec::Binary);
    client
        .execute(Request::Attach { name: "bin".into() })
        .unwrap();
    let (window, ready) = start_window(client);

    ready.recv_timeout(TIMEOUT).unwrap();
    let Ok(WindowUpdate::Snapshot(s1)) = window.take_update().unwrap() else {
        panic!("expected first binary snapshot");
    };
    assert_eq!(s1.revision, 10);
    assert_eq!(
        &s1.panes
            .into_iter()
            .next()
            .unwrap()
            .frame
            .into_frame()
            .unwrap()
            .images[0]
            .image
            .rgba[..],
        &expected_rgba[..]
    );

    ready.recv_timeout(TIMEOUT).unwrap();
    let Ok(WindowUpdate::Snapshot(s2)) = window.take_update().unwrap() else {
        panic!("expected second hydrated snapshot");
    };
    assert_eq!(s2.revision, 11);
    assert_eq!(
        &s2.panes
            .into_iter()
            .next()
            .unwrap()
            .frame
            .into_frame()
            .unwrap()
            .images[0]
            .image
            .rgba[..],
        &expected_rgba[..]
    );

    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(
        window.take_update(),
        Some(Ok(WindowUpdate::Ended))
    ));
    mock.join().unwrap();
}
