use super::*;
use std::time::Duration;

fn push(action: PagePush) -> WindowPush {
    WindowPush {
        pane: 1,
        id: 2,
        generation: 3,
        action,
    }
}

#[test]
fn stalled_writer_preserves_replies_and_reports_one_connection_wide_gap() {
    let (tx, rx) = mpsc::sync_channel(256);
    let mut backlog = Backlog::default();
    let event = || {
        push(PagePush::Event {
            event: "changed".into(),
            payload: serde_json::Value::Null,
        })
    };
    for _ in 0..1024 {
        assert!(backlog.enqueue(&tx, event(), None));
    }
    let reply = push(PagePush::Reply {
        page_req: "saved".into(),
        outcome: Ok(true.into()),
    });
    assert!(backlog.enqueue(&tx, reply, None));
    let backlog = Mutex::new(backlog);
    let mut gaps = 0;
    let mut replies = 0;
    for item in rx.try_iter() {
        match &item.push.action {
            PagePush::Resync => gaps += 1,
            PagePush::Reply { page_req, .. } if page_req == "saved" => replies += 1,
            PagePush::Event { .. } => assert_eq!(gaps, 0),
            _ => panic!("unexpected delivery"),
        }
        Backlog::deliver(&backlog, &item, |_| Ok::<_, ()>(())).unwrap();
    }
    let mut backlog = backlog.into_inner().unwrap();
    assert_eq!((gaps, replies, backlog.bytes, backlog.count), (1, 1, 0, 0));
    assert!(backlog.enqueue(&tx, event(), None));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap().push.action,
        PagePush::Event { .. }
    ));
}

#[test]
fn surface_worker_can_push_to_a_session_pipe_without_reentering_the_runtime() {
    use crate::session_pipe::tests::window_test_pair;
    use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV, ServerEvent, SurfaceServer};
    use serde_json::{Value, json};
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader, Write},
    };
    use uds_windows::UnixStream;

    const WAIT: Duration = Duration::from_secs(5);
    let (server, mut client) = window_test_pair();
    let output = Arc::new(Mutex::new(server.clone()));
    let sink = push_sink(&server, &output, WireCodec::Binary).unwrap();
    let surface = SurfaceServer::start(move |event| {
        if let ServerEvent::Registered {
            instance, ready, ..
        } = event
        {
            // This callback runs on a Tokio worker. The session writer, not this
            // worker, must perform the synchronous pipe write.
            let update = push(PagePush::Event {
                event: "registered".into(),
                payload: instance.into(),
            });
            assert!(sink(update, None));
            ready.complete(Ok(()));
        }
    })
    .unwrap();

    let env: BTreeMap<_, _> = surface.child_env().into_iter().collect();
    let mut socket = UnixStream::connect(&env[ORZMA_SOCK_ENV]).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket.set_write_timeout(Some(WAIT)).unwrap();
    let hello = json!({"op":"hello", "token":env[ORZMA_TOKEN_ENV]});
    let register = json!({"op":"register", "kind":"inline", "html":"<input>"});
    writeln!(socket, "{hello}\n{register}").unwrap();

    let (tx, rx) = mpsc::channel();
    let cancel = client.clone();
    let reader = thread::spawn(move || {
        let _ = wire::WindowReader::default().read(&mut client, WireCodec::Binary, |message| {
            tx.send(message)?;
            Ok(())
        });
    });
    let received = rx.recv_timeout(WAIT);
    cancel.cancel();
    reader.join().unwrap();
    let PagePush::Event { payload, .. } = received.unwrap().action else {
        panic!("missing surface registration on the session pipe");
    };
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["instance"].as_str().unwrap(), payload);
}
