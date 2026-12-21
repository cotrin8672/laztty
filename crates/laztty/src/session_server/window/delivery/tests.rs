use super::*;
use crate::session_wire::PagePush;

#[test]
fn a_full_queue_rejects_without_dropping_an_accepted_close() {
    let used = Mutex::new(Backlog::default());
    let (tx, rx) = mpsc::sync_channel(2);
    let close = |id| WindowPush {
        pane: 1,
        id,
        generation: 1,
        action: PagePush::Closed,
    };
    assert!(lock_or_recover(&used).enqueue(&tx, close(1), None));
    assert!(lock_or_recover(&used).enqueue(&tx, close(2), None));
    assert!(!lock_or_recover(&used).enqueue(&tx, close(3), None));
    for expected in [1, 2] {
        let item = rx.try_recv().unwrap();
        Backlog::deliver(&used, &item, |push| {
            assert_eq!(push.id, expected);
            Ok::<_, ()>(())
        })
        .unwrap();
    }
    let used = lock_or_recover(&used);
    assert_eq!((used.count, used.bytes), (0, 0));
}
