//! Exercise the live queue accounting when a pipe reader sees a message
//! before its write has returned. Only the transport and payload are stand-ins.
use loom::{
    sync::{Arc, Mutex, MutexGuard},
    thread,
};
use std::sync::mpsc;

type OwnedSemaphorePermit = ();
struct WindowPush(usize);
impl WindowPush {
    fn cost(&self) -> usize {
        self.0
    }
}
fn lock_or_recover<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap()
}

#[path = "../src/session_server/window/delivery/backlog.rs"]
mod backlog;
use backlog::Backlog;

#[test]
fn a_visible_but_unfinished_asset_still_counts_against_admission() {
    loom::model(|| {
        let used = Arc::new(Mutex::new(Backlog::default()));
        let (tx, rx) = mpsc::sync_channel(4);
        assert!(
            used.lock()
                .unwrap()
                .enqueue(&tx, WindowPush(96 << 20), None)
        );
        let pending = rx.recv().unwrap();
        let writing = used.clone();
        let (visible, read) = loom::sync::mpsc::channel();
        let (complete, wait) = loom::sync::mpsc::channel();
        let writer = thread::spawn(move || {
            Backlog::deliver(&writing, &pending, |_| {
                visible.send(()).unwrap();
                wait.recv()
            })
            .unwrap();
        });
        read.recv().unwrap();
        assert!(!used.lock().unwrap().enqueue(&tx, WindowPush(1), None));
        complete.send(()).unwrap();
        writer.join().unwrap();
        assert!(used.lock().unwrap().enqueue(&tx, WindowPush(1), None));
        let next = rx.recv().unwrap();
        Backlog::deliver(&used, &next, |_| Ok::<_, ()>(())).unwrap();
        let done = used.lock().unwrap();
        assert_eq!((done.count, done.bytes), (0, 0));
    });
}
