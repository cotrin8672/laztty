use super::*;
use crate::session_wire::Input;
use std::net::{Shutdown, TcpListener, TcpStream};

#[test]
fn window_sends_ordered_input_before_a_withheld_view_and_stops_on_eof() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    let timeout = Some(Duration::from_secs(5));
    for stream in [&peer, &server] {
        stream.set_read_timeout(timeout).unwrap();
        stream.set_write_timeout(timeout).unwrap();
    }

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
        release_server.recv_timeout(timeout.unwrap()).unwrap();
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
    poll.recv_timeout(timeout.unwrap()).unwrap();
    window.focus(true).unwrap();
    for text in ["first", "second"] {
        window
            .send(Command::Input {
                pane: 7,
                input: Input::Text(text.into()),
            })
            .unwrap();
    }
    sent.recv_timeout(timeout.unwrap()).unwrap();
    next.recv_timeout(timeout.unwrap()).unwrap();
    assert_eq!(window.take_clipboard().as_deref(), Some("osc52"));
    assert!(window.take_clipboard().is_none());

    release.send(()).unwrap();
    next.recv_timeout(timeout.unwrap()).unwrap();
    assert!(window.take_update().unwrap().is_err());
    assert!(window.send(Command::TakeSize).is_err());
    mock.join().unwrap();
}
