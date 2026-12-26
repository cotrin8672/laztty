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
        FrameMode::OnDemand,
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

    // Receive the first frame, then detach. Only the data and the metadata
    // remain live while no attachment requests a viewport.
    let (frame, _) = term.frame_for_attachment(5, false);
    assert!(text(&frame).is_empty());
    term.forget_attachment_viewport(5);
    let initial = term.cached_frame();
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
    assert!(Arc::ptr_eq(&initial, &term.cached_frame()));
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
    let fallback = term.cached_frame();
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
        let saved = term.cached_frame();
        assert!(saved.frame.images.is_empty());
        assert!(saved.frame.next_image_frame.is_none());
        wakes
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(Arc::ptr_eq(&saved, &term.cached_frame()));
        let (next, _) = term.frame_for_attachment(1, false);
        if next.images[0].image.rgba != initial_pixels {
            break;
        }
    }
}

#[test]
fn review_retains_the_last_requested_cells_after_a_worker_stops_without_eof() {
    let (write, reads) = crossbeam_channel::bounded(2);
    let (events, wakes) = mpsc::channel();
    let (replies, _) = mpsc::channel();
    let term = deferred(events, reads, replies);
    write.send(b"PREVIOUS_DISPLAY".to_vec()).unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    let (visible, _) = term.frame_for_attachment(5, false);
    assert_eq!(text(&visible), "PREVIOUS_DISPLAY");

    write.send(b"X".to_vec()).unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();

    let stopped: anyhow::Result<()> = term.worker.try_query(|_| {
        panic!("inject a worker failure without closing output");
    });
    assert!(stopped.is_err());
    assert!(!term.exited());
    let (visible_after_failure, history) = term.frame_for_attachment(5, false);
    assert!(history.screen_revision.is_none());
    assert_eq!(text(&visible_after_failure), "PREVIOUS_DISPLAY");
}

#[test]
fn review_reentering_snapshot_from_the_same_worker_does_not_block() {
    let (write, reads) = crossbeam_channel::bounded(2);
    let (events, wakes) = mpsc::channel();
    let (replies, _) = mpsc::channel();
    let term = Arc::new(deferred(events, reads, replies));
    write.send(b"SNAPSHOT_BEFORE_HOOK".to_vec()).unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(text(&term.snapshot()), "SNAPSHOT_BEFORE_HOOK");

    let (done, completed) = mpsc::channel();
    let weak = Arc::downgrade(&term);
    term.worker.schedule_update(move |_| {
        let term = weak.upgrade().unwrap();
        let mut search = HistorySearch::new(String::new(), MatchType::default());
        let snapshot = text(&term.snapshot());
        let search = text(&term.search_snapshot(&mut search));
        let placements = term.webview_placements();
        done.send((snapshot, search, placements.len())).unwrap();
        false
    });
    assert_eq!(
        completed
            .recv_timeout(TIMEOUT)
            .expect("terminal worker blocked on its own request"),
        (
            "SNAPSHOT_BEFORE_HOOK".into(),
            "SNAPSHOT_BEFORE_HOOK".into(),
            0
        ),
    );
}

#[cfg(unix)]
#[test]
fn launcher_chooses_frame_mode_independently_of_its_child_environment() {
    for mode in [FrameMode::Cache, FrameMode::OnDemand] {
        let (events, wakes) = mpsc::channel();
        let term = TerminalSession::spawn_from_launcher(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf MODE_MARKER; read line".into(),
            ],
            (20, 3),
            (10, 20),
            ColorOutput::Auto,
            &std::env::current_dir().unwrap(),
            LauncherEnvironment {
                entries: &[],
                resume_token: None,
                resume_image: None,
            },
            TerminalHooks {
                notify: move |event| {
                    if matches!(event, TerminalEvent::Output) {
                        let _ = events.send(());
                    }
                },
                clipboard: None,
                kitty_graphics: Default::default(),
                terminal_settings: Default::default(),
                frame_mode: mode,
                offline_orzma_apc: false,
            },
        )
        .unwrap();
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(
            text(&term.cached_frame().frame),
            if mode == FrameMode::Cache {
                "MODE_MARKER"
            } else {
                ""
            },
        );
        assert_eq!(text(&term.frame_for_attachment(1, false).0), "MODE_MARKER");
    }
}
