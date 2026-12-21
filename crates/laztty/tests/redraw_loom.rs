//! The production publisher and the consumer's take/acknowledge paths share a
//! loom mutex and atomics. The pixel data is replaced by a frame revision.
use loom::{
    sync::{Arc, Mutex, MutexGuard, atomic::AtomicBool, mpsc},
    thread,
};
use std::sync::Arc as FrameRef;
mod worker {
    use super::{Mutex, MutexGuard};
    pub(super) type Display = u8;
    pub(super) type DisplayFrame = u8;
    pub(super) fn lock_or_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap()
    }
}
enum TerminalEvent {
    Output,
}
struct Front {
    status: FrameRef<u8>,
    cached: FrameRef<u8>,
}
struct Shared {
    display: Mutex<Front>,
    pending: AtomicBool,
    ended: AtomicBool,
    notify: Box<dyn Fn(TerminalEvent) + Send + Sync>,
}
struct TerminalSession {
    shared: Arc<Shared>,
}
#[path = "../../terminal-core/src/redraw.rs"]
mod redraw;

fn setup() -> (TerminalSession, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    (
        TerminalSession {
            shared: Arc::new(Shared {
                display: Mutex::new(Front {
                    status: FrameRef::new(0),
                    cached: FrameRef::new(0),
                }),
                pending: AtomicBool::new(false),
                ended: AtomicBool::new(false),
                notify: Box::new(move |_| tx.send(()).unwrap()),
            }),
        },
        rx,
    )
}

#[test]
fn racing_a_consumer_either_publishes_the_new_frame_or_wakes_again() {
    // Visible panes consume via take; hidden/explicit snapshots acknowledge.
    for take in [true, false] {
        loom::model(move || {
            let (session, rx) = setup();
            let shared = session.shared.clone();
            shared.publish_display(FrameRef::new(1), Some(FrameRef::new(1)), true);
            rx.recv().unwrap();
            let writer = thread::spawn(move || {
                shared.publish_display(FrameRef::new(2), Some(FrameRef::new(2)), true);
            });
            if take {
                assert!(session.take_redraw());
            } else {
                session.acknowledge_redraw();
            }
            let draw = session.shared.display.lock().unwrap();
            assert_eq!(draw.status, draw.cached);
            let seen = *draw.status;
            drop(draw);
            writer.join().unwrap();
            match rx.try_recv() {
                Ok(()) => {
                    assert!(session.take_redraw());
                    assert_eq!(*session.shared.display.lock().unwrap().cached, 2);
                }
                Err(_) => {
                    assert_eq!(seen, 2, "newer frame was never announced");
                }
            }
        });
    }
}

#[test]
fn eof_is_announced_even_while_an_ordinary_redraw_is_pending() {
    loom::model(|| {
        let (session, rx) = setup();
        let producer = session.shared.clone();
        producer.publish_display(FrameRef::new(1), Some(FrameRef::new(1)), true);
        rx.recv().unwrap(); // deliberately leave the redraw pending
        let writer = thread::spawn(move || {
            producer.publish_display(FrameRef::new(2), Some(FrameRef::new(2)), false);
            producer.finish_output();
        });
        rx.recv().unwrap();
        assert!(session.exited());
        assert_eq!(*session.shared.display.lock().unwrap().cached, 2);
        writer.join().unwrap();
    });
}
