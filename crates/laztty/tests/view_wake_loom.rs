//! Share the production version check and condvar wait. Loom does not model
//! elapsed time, so a lost notification deadlocks rather than timing out.
use loom::sync as wake_sync;
use loom::{
    sync::{Arc, Mutex, MutexGuard},
    thread,
};
use std::time::Duration;

fn lock_or_recover<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap()
}
#[path = "../src/session_server/view/wake.rs"]
mod wake;
use wake::ViewWake;

#[test]
fn notify_racing_poll_never_sleeps_on_a_stale_version() {
    loom::model(|| {
        let wake = Arc::new(ViewWake::default());
        let seen = wake.seq();
        let producer = wake.clone();
        let notify = thread::spawn(move || producer.notify());
        wake.wait_timeout(seen, Duration::from_secs(1));
        notify.join().unwrap();
        assert_eq!(wake.seq(), seen.wrapping_add(1));
        assert!(!wake.is_closed());
    });
}

#[test]
fn closing_wakes_all_pollers_even_if_they_observe_the_final_version() {
    loom::model(|| {
        let wake = Arc::new(ViewWake::default());
        let poll = |w: Arc<ViewWake>| {
            thread::spawn(move || {
                let seen = w.seq();
                w.wait_timeout(seen, Duration::from_secs(1));
                assert!(w.is_closed());
            })
        };
        let first = poll(wake.clone());
        let second = poll(wake.clone());
        wake.close();
        first.join().unwrap();
        second.join().unwrap();
    });
}
