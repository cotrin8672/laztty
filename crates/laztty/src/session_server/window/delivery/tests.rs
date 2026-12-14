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
    let mut gaps = 0;
    let mut replies = 0;
    for item in rx.try_iter() {
        match &item.push.action {
            PagePush::Resync => gaps += 1,
            PagePush::Reply { page_req, .. } if page_req == "saved" => replies += 1,
            PagePush::Event { .. } => assert_eq!(gaps, 0),
            _ => panic!("unexpected delivery"),
        }
        backlog.sent(&item);
    }
    assert_eq!((gaps, replies, backlog.bytes, backlog.count), (1, 1, 0, 0));
    assert!(backlog.enqueue(&tx, event(), None));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap().push.action,
        PagePush::Event { .. }
    ));
}
