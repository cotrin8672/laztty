//! Test both ends of the real status -> coalesced output wake handoff.
use loom::sync as output_sync;
use loom::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use std::sync::OnceLock;
#[path = "../src/output_wake.rs"]
mod output_wake;
use output_wake::{SessionKey, Wake};
#[derive(Default)]
struct Status {
    deleted: AtomicBool,
    stopped: AtomicBool,
    report_pending: AtomicBool,
    wake: OnceLock<Wake>,
}
#[path = "../src/persistence/writer/status.rs"]
mod status;

#[test]
fn draining_an_earlier_wake_does_not_lose_deletion_or_abandonment() {
    for deleted in [false, true] {
        loom::model(move || {
            let (send, rx) = mpsc::channel();
            let wake = Wake::new(
                SessionKey {
                    name: "work".into(),
                    id: 1,
                },
                send,
            );
            let s = Arc::new(Status::default());
            assert!(s.wake.set(wake.clone()).is_ok());
            assert_eq!(wake.key().id, 1);
            wake.ready();
            let first = rx.recv().unwrap();
            let other = s.clone();
            let worker = thread::spawn(move || other.record_exit(deleted));
            let read = |k: &SessionKey| {
                assert_eq!(&*k.name, "work");
                (
                    s.deleted.load(Ordering::Acquire),
                    s.stopped.load(Ordering::Acquire),
                )
            };
            let seen = first.drain(read);
            worker.join().unwrap();
            let final_state = rx.try_recv().map(|last| last.drain(read)).unwrap_or(seen);
            assert_eq!(final_state, (deleted, !deleted));
        });
    }
}

#[test]
fn dropping_an_unacknowledged_report_reopens_reporting_before_waking() {
    loom::model(|| {
        let (send, rx) = mpsc::channel();
        let wake = Wake::new(
            SessionKey {
                name: "work".into(),
                id: 1,
            },
            send,
        );
        let s = Arc::new(Status::default());
        assert!(s.wake.set(wake.clone()).is_ok());
        let report = status::Report::new(&s);
        assert!(s.report_pending.load(Ordering::Acquire));
        wake.ready();
        let first = rx.recv().unwrap();
        let worker = thread::spawn(move || drop(report));
        let seen = first.drain(|_| !s.report_pending.load(Ordering::Acquire));
        worker.join().unwrap();
        assert!(
            rx.try_recv()
                .map(|w| w.drain(|_| !s.report_pending.load(Ordering::Acquire)))
                .unwrap_or(seen)
        );
    });
}
