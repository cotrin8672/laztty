use super::*;
use std::time::Instant;

const TIMEOUT: Duration = Duration::from_secs(5);

fn deferred(
    events: mpsc::Sender<()>,
    reads: crossbeam_channel::Receiver<Vec<u8>>,
    replies: mpsc::Sender<Vec<u8>>,
) -> TerminalSession {
    TerminalSession::test_session_with_frame_mode(
        || {
            let size = Size::new(20, 3).unwrap();
            let mut screen = Screen::new(size).unwrap();
            screen.ghostty.set_cell_size(10, 20);
            screen.ghostty.resize(size).unwrap();
            screen
        },
        move |event| {
            if matches!(event, TerminalEvent::Output) {
                let _ = events.send(());
            }
        },
        reads,
        replies,
        worker::FrameMode::OnDemand,
    )
}

fn text(frame: &Frame) -> String {
    frame.cells.iter().map(|c| c.text.as_str()).collect()
}

#[test]
fn detached_output_keeps_history_metadata_and_replies_without_rebuilding_fallback() {
    let (write, reads) = crossbeam_channel::bounded(2);
    let (events, wakes) = mpsc::channel();
    let (replies, received) = mpsc::channel();
    let term = deferred(events, reads, replies);
    let initial = term.latest_display().cached.clone();

    // Receive the first frame, then detach. Only the data and the metadata
    // remain live while no attachment requests a viewport.
    let (frame, _) = term.frame_for_attachment(5, false);
    assert!(text(&frame).is_empty());
    term.forget_attachment_viewport(5);
    write
        .send(b"first\r\nsecond\r\nthird\r\nfourth\r\n".to_vec())
        .unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    term.acknowledge_redraw();
    write
        .send(b"\x1b]7;file:///C:/project\x07\x1b]9;4;1;42\x07latest\x1b[5n".to_vec())
        .unwrap();
    assert_eq!(received.recv_timeout(TIMEOUT).unwrap(), b"\x1b[0n");
    wakes.recv_timeout(TIMEOUT).unwrap();
    assert!(Arc::ptr_eq(&initial, &term.latest_display().cached));
    assert_eq!(term.display_directory().as_deref(), Some("/C:/project"));
    assert_eq!(
        term.progress().and_then(|progress| progress.percent),
        Some(42)
    );

    // A fresh attachment must not get that cached blank frame or lose history.
    let (frame, history) = term.frame_for_attachment(9, false);
    assert_eq!(history.rows, 2);
    assert_eq!(text(&frame), "thirdfourthlatest");
    assert!(term.scroll_attachment_by_lines(9, 2));
    let (older, _) = term.frame_for_attachment(9, false);
    assert_eq!(text(&older), "firstsecondthird");
    let (fresh, _) = term.frame_for_attachment(10, false);
    assert_eq!(text(&fresh), "thirdfourthlatest");

    drop(write);
    while !term.exited() {
        wakes.recv_timeout(TIMEOUT).unwrap();
    }
    let fallback = term.latest_display().cached.clone();
    assert_eq!(fallback.history.rows, 2);
    assert_eq!(text(&fallback.frame), "thirdfourthlatest");
    assert_eq!(term.progress(), None);
}

#[test]
fn requested_view_receives_animation_wakes_without_more_pty_output() {
    let (write, reads) = crossbeam_channel::bounded(2);
    let (events, wakes) = mpsc::channel();
    let (replies, _received) = mpsc::channel();
    let term = deferred(events, reads, replies);
    let initial = term.latest_display().cached.clone();
    // Two distinct 140ms frames, from the same Kitty protocol as a PTY app.
    write
        .send(
            concat!(
                "\x1b_Gq=2,a=T,i=2,f=32,s=1,v=1,C=1;/wAA/w==\x1b\\",
                "\x1b_Gq=2,a=f,i=2,f=32,s=1,v=1,z=140;AAD/ZA==\x1b\\",
                "\x1b_Gq=2,a=a,i=2,r=1,z=140,s=3;\x1b\\",
            )
            .as_bytes()
            .to_vec(),
        )
        .unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    let (first, _) = term.frame_for_attachment(1, false);
    assert!(first.next_image_frame.is_some());
    let initial_pixels = first.images[0].image.rgba.clone();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        // This wait is necessary: an explicit view request could otherwise
        // tick the animation itself and mask a lost worker notification.
        wakes
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let (next, _) = term.frame_for_attachment(1, false);
        if next.images[0].image.rgba != initial_pixels {
            break;
        }
    }
    assert!(Arc::ptr_eq(&initial, &term.latest_display().cached));
}
