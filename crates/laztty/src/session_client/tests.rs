use super::*;
use crate::session_wire::Input;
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
                epoch: 1
            }
        ));
        for expected in ["first", "second"] {
            let request = wire::read(&mut server).unwrap();
            assert!(matches!(request, Request::Command {
                layout: None,
                command: Command::Input { pane: 7, input: Input::Text(text) },
            } if text == expected));
        }
        wire::write(
            &mut server,
            &WindowReply {
                view: Reply::Unchanged,
                clipboard: Some(ClipboardWrite {
                    text: "osc52".into(),
                    epoch: 1,
                }),
                copied: None,
                notice: None,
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
            })
            .unwrap();
    }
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
fn full_input_queue_delivers_the_latest_focus_when_writes_resume() {
    let (peer, mut server) = connected_streams();
    let shutdown = peer.try_clone().unwrap();
    let (resume, paused) = mpsc::sync_channel(1);
    let client = SessionClient {
        window_started: false,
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
            view: Reply::Unchanged,
            clipboard: Some(ClipboardWrite {
                epoch: 1,
                text: "old focus".into(),
            }),
            copied: None,
            notice: None,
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
            epoch: 3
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
