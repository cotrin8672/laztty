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
        WireCodec::Binary,
        wire::Lane::View,
        reply,
    )
}

impl SessionClient {
    pub(crate) fn test_window_on_pipe(
        pipe: session_pipe::Pipe,
        scope: Option<Scope>,
        name: &str,
    ) -> (WindowConnection, mpsc::Receiver<()>, bool) {
        let mut client = Self::handshake(
            pipe.clone(),
            pipe.clone(),
            move || pipe.cancel(),
            "test",
            scope,
        )
        .unwrap();
        client
            .execute(Request::Attach { name: name.into() })
            .unwrap();
        let reports_owner = client.host_desktop();
        let (window, ready) = start_window(client);
        (window, ready, reports_owner)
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

fn test_connection(scope: Option<Scope>, host_desktop: bool) -> (SessionClient, TcpStream) {
    let (peer, mut server) = connected_streams();
    wire::write(
        &mut server,
        &Reply::Hello {
            version: wire::VERSION,
            build: "test".into(),
            instance: "instance".into(),
            server_pid: 1,
            host_desktop,
        },
    )
    .unwrap();
    let shutdown = peer.try_clone().unwrap();
    let client = SessionClient::handshake(
        peer.try_clone().unwrap(),
        peer,
        move || {
            let _ = shutdown.shutdown(Shutdown::Both);
        },
        "test",
        scope,
    )
    .unwrap();
    assert!(
        matches!(wire::read(&mut server).unwrap(), Request::Hello {version:wire::VERSION, build} if build=="test")
    );
    (client, server)
}

fn prepared_test_connection() -> (SessionClient, TcpStream) {
    let (mut client, mut server) = test_connection(None, false);
    write_control(&mut server, &Reply::Ok).unwrap();
    client.prepare_window().unwrap();
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::StartWindow
    ));
    (client, server)
}

fn read_request(server: &mut TcpStream) -> Result<Request> {
    wire::read_with(server, WireCodec::Binary)
}

fn write_control(server: &mut TcpStream, reply: &Reply) -> Result<()> {
    wire::write_with(server, reply, WireCodec::Binary)
}

#[test]
fn external_stream_never_grants_host_desktop() {
    for (scope, claimed, allowed) in [
        (None, true, false),
        (None, false, false),
        (Some(Scope::Logon), true, true),
        (Some(Scope::SshShare), false, false),
    ] {
        let (client, _server) = test_connection(scope, claimed);
        assert_eq!(client.host_desktop(), allowed);
    }
}

#[test]
fn ssh_shared_connection_reports_the_attached_session_name() {
    let (client, mut server) = test_connection(Some(Scope::SshShare), false);
    let (release, held) = mpsc::channel();
    let mock = thread::spawn(move || {
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::AttachedSession
        ));
        wire::write_with(
            &mut server,
            &Reply::AttachedSession {
                name: "shared-name".into(),
                id: "test-1".into(),
                ssh_share: true,
            },
            WireCodec::Binary,
        )
        .unwrap();
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::StartWindow
        ));
        wire::write_with(&mut server, &Reply::Ok, WireCodec::Binary).unwrap();
        let _ = held.recv_timeout(TIMEOUT);
    });
    let (window, _ready) = start_window(client);
    assert_eq!(window.session_name(), Some("shared-name"));
    let _ = release.send(());
    mock.join().unwrap();
}

#[test]
fn client_refuses_a_mismatched_version_or_build_before_writing_commands() {
    use std::io::Read;
    for (version, build, why) in [
        (wire::VERSION - 1, "test", "protocol version"),
        (wire::VERSION, "other", "session build"),
    ] {
        let (peer, mut server) = connected_streams();
        wire::write(
            &mut server,
            &Reply::Hello {
                version,
                build: build.into(),
                instance: "peer".into(),
                server_pid: 2,
                host_desktop: false,
            },
        )
        .unwrap();
        let result = SessionClient::from_stream(peer.try_clone().unwrap(), peer, || {}, "test");
        assert!(
            result
                .err()
                .expect("incompatible peer")
                .to_string()
                .contains(why),
            "{why}"
        );
        assert!(
            matches!(wire::read(&mut server).unwrap(),Request::Hello {version:wire::VERSION,build} if build=="test")
        );
        assert_eq!(server.read(&mut [0]).unwrap(), 0, "no post-hello request");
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
                host_desktop: false,
            },
        )
        .unwrap();
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::Attach { .. }
        ));
        write_control(&mut server, &Reply::Ok).unwrap();
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::StartWindow
        ));
        write_control(&mut server, &Reply::Ok).unwrap();
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::PollCells {
                resync: false,
                after: None
            }
        ));
        poll_seen.send(()).unwrap();

        // Keep the original Poll pending until focus and both inputs arrive.
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::WindowFocus {
                focused: true,
                epoch: 1,
            }
        ));
        for expected in ["first", "second"] {
            let request = read_request(&mut server).unwrap();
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
            read_request(&mut server).unwrap(),
            Request::PaneCommand {
                pane_id: 7,
                command: Command::NewTab
            }
        ));
        write_reply(
            &mut server,
            &WindowReply {
                view_action: None,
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
        "test",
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
    assert_eq!(window.take_clipboard(true).as_deref(), Some("osc52"));
    assert!(window.take_clipboard(true).is_none());

    release.send(()).unwrap();
    next.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().unwrap().is_err());
    assert!(window.send(Command::TakeSize).is_err());
    mock.join().unwrap();
}

#[test]
fn coalesced_window_snapshots_keep_bounded_ordered_shell_events() {
    let (client, mut server) = prepared_test_connection();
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
            read_request(&mut server).unwrap(),
            Request::PollCells { resync: false, after } if after == expected_after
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
                view_action: None,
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
    // Supply the handshake and control replies up front. The test still checks the client's
    // requests and exercises the same handshake path as an attachment.
    wire::write(
        server,
        &serde_json::json!({"Hello": {
            "version": wire::VERSION, "build": "test",
            "instance": "clipboard-client-test", "server_pid": 1, "host_desktop":false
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
        "test",
    )
    .unwrap();
    assert!(matches!(wire::read(server).unwrap(), Request::Hello { .. }));
    write_control(server, &Reply::Ok).unwrap();
    client.prepare_window().unwrap();
    assert!(matches!(
        read_request(server).unwrap(),
        Request::StartWindow
    ));
    start_window(client)
}

#[test]
fn denied_osc52_write_is_drained_but_manual_copy_is_retained() {
    let (peer, mut server) = connected_streams();
    let (window, ready) = attached_window(peer, &mut server);
    window.focus(true).unwrap();
    for allow in [false, true] {
        loop {
            match read_request(&mut server).unwrap() {
                Request::PollCells { .. } => break,
                Request::WindowFocus { focused, epoch } => assert_eq!((focused, epoch), (true, 1)),
                _ => panic!("unexpected request"),
            }
        }
        write_reply(
            &mut server,
            &WindowReply {
                link: None,
                dnd: Vec::new(),
                view: Reply::Unchanged,
                clipboard: Some(ClipboardWrite {
                    text: "osc52 text".into(),
                    epoch: 1,
                    part: None,
                }),
                copied: Some("manual copy".into()),
                notice: None,
                clipboard_read: None,
                program_prompt: None,
                view_action: None,
            },
        )
        .unwrap();
        ready.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(
            window.take_clipboard(allow).as_deref(),
            allow.then_some("osc52 text")
        );
        // If the policy is later changed, an old denied write must not appear.
        assert!(window.take_clipboard(true).is_none());
        assert_eq!(window.take_copied_output().as_deref(), Some("manual copy"));
    }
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
            match read_request(&mut server).unwrap() {
                Request::PollCells { .. } => break,
                Request::WindowFocus { focused, epoch } => assert_eq!((focused, epoch), (true, 1)),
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
    assert!(
        window.take_clipboard(true).is_none(),
        "only part of the text"
    );
    // A part of a different text is an error; the incomplete text is dropped.
    reply(write(2, first.len()), None);
    reply(write(1, first.len()), None);
    assert!(window.take_clipboard(true).is_none());
    let mut offset = 0;
    while offset < text.len() {
        let (_, slice) = clipboard_part(3, &text, offset);
        reply(write(3, offset), None);
        offset += slice.len();
    }
    assert_eq!(window.take_clipboard(true).as_deref(), Some(text.as_str()));

    let prompt = ClipboardReadPrompt { id: 9, pane: 7 };
    reply(None, Some(prompt));
    assert_eq!(window.take_clipboard_read(), Some(prompt));
    assert_eq!(window.take_clipboard_read(), None);
    window.answer_clipboard_read(9, Some(text.clone()));
    let mut parts = ClipboardParts::default();
    let received = loop {
        match read_request(&mut server).unwrap() {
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
            Request::PollCells { .. } | Request::WindowFocus { .. } => {}
            _ => panic!("unexpected request"),
        }
    };
    assert_eq!(received, text);
    window.answer_clipboard_read(10, None);
    loop {
        match read_request(&mut server).unwrap() {
            Request::ClipboardReply {
                id: 10,
                text: None,
                part: None,
            } => break,
            Request::PollCells { .. } | Request::WindowFocus { .. } => {}
            _ => panic!("unexpected request"),
        }
    }
}

#[test]
fn selection_stays_pending_until_a_poll_written_after_it_replies() {
    let (client, mut server) = prepared_test_connection();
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
        view_action: None,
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
        read_request(&mut server).unwrap(),
        Request::PollCells {
            resync: false,
            after: None
        }
    ));
    assert!(!window.selection_pending());
    window.send(Command::FocusTab(0)).unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        read_request(&mut server).unwrap(),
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
        read_request(&mut server).unwrap(),
        Request::PollCells {
            resync: false,
            after: Some(1)
        }
    ));
    write_reply(&mut server, &reply(Reply::Snapshot(snapshot(2)))).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.selection_pending());
    assert!(window.take_update().unwrap().is_ok());
    assert!(!window.selection_pending());

    // An unchanged view also confirms a rejected selection change. Answer the
    // poll already written so the next one follows the command.
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::PollCells {
            resync: false,
            after: Some(2)
        }
    ));
    window
        .send(Command::FocusDirection(laztty_session::Direction::Left))
        .unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::Command {
            command: Command::FocusDirection(_),
            ..
        }
    ));
    write_reply(&mut server, &reply(Reply::Unchanged)).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.selection_pending());
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::PollCells {
            resync: false,
            after: Some(2)
        }
    ));
    write_reply(&mut server, &reply(Reply::Unchanged)).unwrap();
    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(window.take_update().is_none());
    assert!(!window.selection_pending());
}

#[test]
fn a_stalled_gui_rejects_large_assets_but_preserves_close_order() {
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
    assert!(
        state
            .queue_webview(push(PagePush::Asset {
                request: 7,
                status: 200,
                mime: "text/html".into(),
                bytes: vec![1, 2],
            }))
            .unwrap()
    );
    assert!(state.queue_webview(push(PagePush::Closed)).unwrap());
    assert!(state.needs_page_drain());
    assert!(matches!(state.pushes.pop_front().unwrap().action,
        PagePush::Asset { request: 7, status: 503, bytes, .. } if bytes.is_empty()));
    assert!(matches!(
        state.pushes.pop_front().unwrap().action,
        PagePush::Closed
    ));
}

#[test]
fn full_input_queue_delivers_latest_focus_when_writes_resume() {
    let (mut client, mut server) = test_connection(None, false);
    let (resume, paused) = mpsc::sync_channel(1);
    let transport = std::mem::replace(&mut client.writer, Box::new(std::io::sink()));
    client.writer = Box::new(PausePollFlush {
        peer: transport,
        start_written: false,
        resume: Some(paused),
    });
    let (window, ready) = start_window(client);

    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::StartWindow
    ));
    write_control(&mut server, &Reply::Ok).unwrap();
    // Once the first poll is visible, flush holds the writer in place until
    // resume is signaled. Every queued command therefore occupies a slot.
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::PollCells {
            resync: false,
            after: None
        }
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
    write_reply(
        &mut server,
        &WindowReply {
            view_action: None,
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
    assert!(window.take_clipboard(true).is_none());

    resume.send(()).unwrap();
    assert!(matches!(
        read_request(&mut server).unwrap(),
        Request::WindowFocus {
            focused: true,
            epoch: 3,
        }
    ));
    let mut index = 0;
    let mut polled = false;
    while index < INPUT_QUEUE_CAPACITY || !polled {
        match read_request(&mut server).unwrap() {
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
            Request::PollCells {
                resync: false,
                after: None,
            } if !polled => polled = true,
            _ => panic!("unexpected request while draining the input queue"),
        }
    }
    assert_eq!(index, INPUT_QUEUE_CAPACITY);
}

struct PausePollFlush {
    peer: Box<dyn Write + Send>,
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
fn fixed_binary_stream_hydrates_cached_images() {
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
    // PollCells acknowledges decoding, not consumption by the UI. Prevent
    // the next snapshot or Ended from replacing the one under test.
    let (consumed, wait_for_ui) = mpsc::channel();
    let mock = thread::spawn(move || {
        let Request::Hello {
            version: wire::VERSION,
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
                host_desktop: false,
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
            Request::PollCells {
                resync: false,
                after: None
            }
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
                view_action: None,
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
            Request::PollCells {
                resync: false,
                after: Some(10)
            }
        ));
        wait_for_ui.recv_timeout(TIMEOUT).unwrap();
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
                view_action: None,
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
            Request::PollCells {
                resync: false,
                after: Some(11)
            }
        ));
        wait_for_ui.recv_timeout(TIMEOUT).unwrap();
        wire::write_window(
            &Mutex::new(&mut server),
            WireCodec::Binary,
            wire::Lane::View,
            &WindowReply {
                view_action: None,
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
        "test",
    )
    .unwrap();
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
    consumed.send(()).unwrap();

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
    consumed.send(()).unwrap();

    ready.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(
        window.take_update(),
        Some(Ok(WindowUpdate::Ended))
    ));
    mock.join().unwrap();
}

#[test]
fn local_view_control_is_delivered_and_acknowledged_but_remote_injection_is_rejected() {
    for (scope, claimed_host, allowed) in [
        (Some(Scope::Logon), true, true),
        (Some(Scope::Logon), false, false),
        (Some(Scope::SshShare), true, false),
        (None, true, false),
    ] {
        let (mut client, mut server) = test_connection(scope, claimed_host);
        write_control(&mut server, &Reply::Ok).unwrap();
        client.prepare_window().unwrap();
        assert!(matches!(
            read_request(&mut server).unwrap(),
            Request::StartWindow
        ));
        let (window, ready) = start_window(client);
        loop {
            match read_request(&mut server).unwrap() {
                Request::PollCells { .. } => break,
                Request::WindowFocus { .. } => (),
                _ => panic!("unexpected request before view"),
            }
        }
        write_reply(
            &mut server,
            &WindowReply {
                view_action: Some(wire::ViewInvocation {
                    ticket: 9,
                    pane_id: None,
                    expires_at_ms: u64::MAX,
                    action: wire::ViewAction::IncreaseFontSize,
                }),
                link: None,
                dnd: Vec::new(),
                view: Reply::Unchanged,
                clipboard: None,
                copied: None,
                notice: None,
                clipboard_read: None,
                program_prompt: None,
            },
        )
        .unwrap();
        ready.recv_timeout(TIMEOUT).unwrap();
        if allowed {
            assert_eq!(window.take_view_action().unwrap().ticket, 9);
            assert!(window.take_view_action().is_none());
            window
                .finish_view_action(9, Some("fixture error".into()))
                .unwrap();
            loop {
                match read_request(&mut server).unwrap() {
                    Request::ViewActionResult { ticket, error } => {
                        assert_eq!(ticket, 9);
                        assert_eq!(error.as_deref(), Some("fixture error"));
                        break;
                    }
                    Request::PollCells { .. } | Request::WindowFocus { .. } => {}
                    _ => panic!("unexpected response"),
                }
            }
        } else {
            assert!(window.take_view_action().is_none());
            assert!(
                matches!(window.take_update(), Some(Err(error)) if error.to_string().contains("remote window action"))
            );
        }
    }
}
