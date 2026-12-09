use crate::{Screen, Size, TerminalSession};
use std::sync::mpsc;

#[test]
fn resize_keeps_the_grid_while_a_closed_pty_drains() {
    let (writer, replies) = mpsc::channel();
    let session = TerminalSession::test_session(
        || Screen::new(Size::new(8, 2).unwrap()).unwrap(),
        |_| panic!("skipped resize produced a redraw"),
        crossbeam_channel::never(),
        writer,
    );

    session.resize(10, 3).unwrap();
    assert!(!session.exited());
    let frame = session.snapshot();
    assert_eq!((frame.cols, frame.rows), (8, 2));
    assert!(matches!(replies.try_recv(), Err(mpsc::TryRecvError::Empty)));
}
