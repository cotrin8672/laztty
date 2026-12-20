//! The actual admission, accounting and write transitions. Only the page
//! payload, cost and blocking pipe write are stand-ins.
use loom::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};
use std::sync::mpsc;

type OwnedSemaphorePermit = ();
struct WindowPush {
    action: PagePush,
}
enum PagePush {
    Event { version: usize },
    Resync,
}
impl WindowPush {
    fn cost(&self) -> usize {
        1
    }
}
fn lock_or_recover<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap()
}

#[path = "../src/session_server/window/delivery/backlog.rs"]
mod backlog;
use backlog::Backlog;

#[test]
fn a_refresh_or_subsequent_push_observes_the_latest_event() {
    loom::model(|| {
        let used = Arc::new(Mutex::new(Backlog::default()));
        let (tx, rx) = mpsc::sync_channel(256);
        // Put a real resync at the head of the queue.
        for version in 0..129 {
            assert!(used.lock().unwrap().enqueue(
                &tx,
                WindowPush {
                    action: PagePush::Event { version }
                },
                None
            ));
        }
        for _ in 0..128 {
            let item = rx.recv().unwrap();
            Backlog::deliver(&used, &item, |_| Ok::<_, ()>(())).unwrap();
        }
        let gap = rx.recv().unwrap();
        assert!(matches!(gap.push.action, PagePush::Resync));
        let current = Arc::new(AtomicUsize::new(1));
        let writer_used = used.clone();
        let (visible, read) = loom::sync::mpsc::channel();
        let writer = thread::spawn(move || {
            Backlog::deliver(&writer_used, &gap, |_| visible.send(())).unwrap();
        });
        let version = current.clone();
        let admission = used.clone();
        let producer = thread::spawn(move || {
            version.store(2, Ordering::SeqCst);
            assert!(admission.lock().unwrap().enqueue(
                &tx,
                WindowPush {
                    action: PagePush::Event { version: 2 }
                },
                None
            ));
        });
        read.recv().unwrap();
        let refreshed = current.load(Ordering::SeqCst);
        writer.join().unwrap();
        producer.join().unwrap();
        if let Ok(next) = rx.try_recv() {
            assert!(matches!(next.push.action, PagePush::Event { version: 2 }));
            Backlog::deliver(&used, &next, |_| Ok::<_, ()>(())).unwrap();
        } else {
            assert_eq!(
                refreshed, 2,
                "an event newer than the visible resync went missing"
            );
        }
        let done = used.lock().unwrap();
        assert_eq!((done.count, done.bytes), (0, 0));
    });
}
