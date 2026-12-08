use loom::sync as output_sync;
use loom::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

#[path = "../src/session_server/output_wake.rs"]
mod output_wake;

use output_wake::{SessionKey, Wake};

#[test]
fn child_exit_racing_a_drain_is_observed() {
    loom::model(|| {
        let (output, ready) = mpsc::channel();
        let key = SessionKey {
            name: "session".into(),
            id: 1,
        };
        let wake = Wake::new(key.clone(), output);
        assert_eq!(wake.key().id, key.id);
        wake.ready();
        let first = ready.recv().unwrap();

        let ended = Arc::new(AtomicBool::new(false));
        let producer_ended = ended.clone();
        let producer = thread::spawn(move || {
            producer_ended.store(true, Ordering::Release);
            wake.ready();
        });
        let observed = first.drain(|key| {
            assert_eq!(&*key.name, "session");
            ended.load(Ordering::Acquire)
        });
        producer.join().unwrap();

        match ready.try_recv() {
            Ok(next) => assert!(next.drain(|_| ended.load(Ordering::Acquire))),
            Err(_) => assert!(
                observed,
                "the last wake was coalesced without observing exit"
            ),
        }
    });
}
