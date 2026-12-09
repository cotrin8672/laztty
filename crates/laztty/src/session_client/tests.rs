use super::*;
use crate::session_wire::{Input, PaneEvent};
use laztty_core::ShellEvent;
use std::net::{Shutdown, TcpListener, TcpStream};

const TIMEOUT: Duration = Duration::from_secs(5);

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
        wire::write(
            &mut server,
            &WindowReply {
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
    let (wake, next) = mpsc::channel();
    let window = client
        .start(move || {
            let _ = wake.send(());
        })
        .unwrap();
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
        reader: Box::new(peer.try_clone().unwrap()),
        writer: Box::new(peer),
        lifetime: ConnectionLifetime(Arc::new(Disconnect {
            stopped: AtomicBool::new(false),
            cancel: Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }),
        })),
    };
    let (wake, ready) = mpsc::channel();
    let window = client
        .start(move || {
            let _ = wake.send(());
        })
        .unwrap();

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
        wire::write(
            &mut server,
            &WindowReply {
                dnd: Vec::new(),
                view: Reply::Snapshot(snapshot),
                clipboard: None,
                copied: None,
                notice: None,
                clipboard_read: None,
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
    let (wake, ready) = mpsc::channel();
    let window = client
        .start(move || {
            let _ = wake.send(());
        })
        .unwrap();
    (window, ready)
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
        wire::write(&mut server, &message).unwrap();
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
        reader: Box::new(peer.try_clone().unwrap()),
        writer: Box::new(peer),
        lifetime: ConnectionLifetime(Arc::new(Disconnect {
            stopped: AtomicBool::new(false),
            cancel: Box::new(move || {
                let _ = shutdown.shutdown(Shutdown::Both);
            }),
        })),
    };
    let (wake, ready) = mpsc::channel();
    let window = client
        .start(move || {
            let _ = wake.send(());
        })
        .unwrap();
    let snapshot = |revision| Snapshot {
        revision,
        layout_revision: 1,
        grid: (80, 24),
        active: 7,
        tab: 0,
        tabs: 2,
        labels: Vec::new(),
        panes: Vec::new(),
        scroll_ack: None,
        user_var_events: Vec::new(),
    };
    let reply = |view| WindowReply {
        dnd: Vec::new(),
        view,
        clipboard: None,
        clipboard_read: None,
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
    wire::write(&mut server, &reply(Reply::Snapshot(snapshot(1)))).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().unwrap().is_ok());
    assert!(window.selection_pending());

    // A pending snapshot from a later poll ends it once the window takes it.
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: Some(1) }
    ));
    wire::write(&mut server, &reply(Reply::Snapshot(snapshot(2)))).unwrap();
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
        .send(Command::FocusDirection(crate::config::Direction::Left))
        .unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Command {
            command: Command::FocusDirection(_),
            ..
        }
    ));
    wire::write(&mut server, &reply(Reply::Unchanged)).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        wire::read(&mut server).unwrap(),
        Request::Poll { after: Some(2) }
    ));
    wire::write(&mut server, &reply(Reply::Unchanged)).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().is_none());
    assert!(!window.selection_pending());
}

#[test]
fn full_input_queue_delivers_the_latest_focus_when_writes_resume() {
    let (peer, mut server) = connected_streams();
    let shutdown = peer.try_clone().unwrap();
    let (resume, paused) = mpsc::sync_channel(1);
    let client = SessionClient {
        window_started: false,
        local_pipe: false,
        features: Vec::new(),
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
    let (wake, ready) = mpsc::channel();
    let window = client
        .start(move || {
            let _ = wake.send(());
        })
        .unwrap();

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
    for focused in [true, false, true, true] {
        window.focus(focused).unwrap();
    }

    wire::write(
        &mut server,
        &WindowReply {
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
            epoch: 3,
            clipboard_transfer: true,
        }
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
