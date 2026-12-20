//! Exercise the same registry lock, freeze decision and Starting -> Running
//! transition as open_session and the logoff handler. Native tests cover
//! Session::freeze / thaw and clean writers; this model covers discovery.
use loom::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use std::collections::BTreeMap;

#[derive(Default)]
struct Session(AtomicBool);
impl Session {
    fn freeze(&self) {
        self.0.store(true, Ordering::Release);
    }
}
struct SessionKey {
    name: std::sync::Arc<str>,
}
enum Slot {
    Running(Arc<Session>),
    Starting(()),
}
struct Server {
    frozen: AtomicBool,
    sessions: Mutex<BTreeMap<std::sync::Arc<str>, Slot>>,
}
fn lock_or_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap()
}
#[path = "../src/session_server/registry.rs"]
mod registry;

#[test]
fn publication_is_neither_missed_by_a_query_nor_stranded_after_cancel() {
    for cancel in [false, true] {
        loom::model(move || {
            let key = SessionKey {
                name: "late".into(),
            };
            let server = Arc::new(Server {
                frozen: AtomicBool::new(false),
                sessions: Mutex::new(BTreeMap::from([(key.name.clone(), Slot::Starting(()))])),
            });
            let session = Arc::new(Session::default());
            let registry = server.clone();
            let late = session.clone();
            let publisher = thread::spawn(move || registry.publish(&key, &late));
            // The hidden window dispatches these messages in sequence. It
            // does not serialize their snapshots with a concurrent publisher.
            for s in server.snapshot_gate(false) {
                s.freeze();
            }
            if cancel {
                for s in server.snapshot_gate(true) {
                    s.0.store(false, Ordering::Release);
                }
            }
            publisher.join().unwrap();
            assert_eq!(session.0.load(Ordering::Acquire), !cancel);
            assert_eq!(server.frozen.load(Ordering::Acquire), !cancel);
            assert!(
                matches!(server.sessions.lock().unwrap().get("late"), Some(Slot::Running(s)) if Arc::ptr_eq(s,&session))
            );
        });
    }
}
