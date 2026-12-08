use crate::{Screen, Shared, Size, TerminalSession};
use std::sync::{Arc, Mutex, mpsc};

#[test]
fn resize_keeps_the_grid_while_a_closed_pty_drains() {
    let (writer, replies) = mpsc::channel();
    let session = TerminalSession {
        #[cfg(windows)]
        interrupt: None,
        shared: Arc::new(Shared {
            screen: Mutex::new(Screen::new(Size::new(8, 2).unwrap()).unwrap()),
            notify: Box::new(|_| panic!("skipped resize produced a redraw")),
            pending: Default::default(),
            output_interval_ns: Default::default(),
            input_revision: Default::default(),
            ended: Default::default(),
        }),
        master: Default::default(),
        writer,
        killer: Default::default(),
    };

    session.resize(10, 3).unwrap();
    assert!(!session.exited());
    let frame = session.snapshot();
    assert_eq!((frame.cols, frame.rows), (8, 2));
    assert!(matches!(replies.try_recv(), Err(mpsc::TryRecvError::Empty)));
}
