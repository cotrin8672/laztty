use super::*;
use crate::session_server::SessionKey;
use laztty_surface::{PIPE_ENV, PipeReply, PipeRequest, TOKEN_ENV};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::Path,
    time::{Duration, Instant},
};

fn read(client: &mut BufReader<File>) -> PipeReply {
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn request(pane: &mut Pane, terminal: &TerminalSession, path: &Path) -> (BufReader<File>, u64) {
    let env: BTreeMap<_, _> = pane.listener.child_env().into_iter().collect();
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&env[PIPE_ENV])
        .unwrap();
    let mut client = BufReader::new(pipe);
    let hello = PipeRequest::hello(env[TOKEN_ENV].clone());
    writeln!(
        client.get_mut(),
        "{}",
        serde_json::to_string(&hello).unwrap()
    )
    .unwrap();
    read(&mut client).into_ack().unwrap();
    let open = PipeRequest::open(path.to_path_buf(), CellSize { cols: 16, rows: 3 });
    writeln!(
        client.get_mut(),
        "{}",
        serde_json::to_string(&open).unwrap()
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while pane.form.is_none() {
        assert!(Instant::now() < until);
        pane.poll(terminal, (8, 16), &mut Vec::new(), 1);
        std::thread::sleep(Duration::from_millis(2));
    }
    let ticket = read(&mut client).into_ticket().unwrap();
    assert_eq!(
        terminal.inline_anchor(&ticket),
        laztty_core::InlineAnchor::Pending
    );
    (client, pane.form.as_ref().unwrap().document.id)
}

#[test]
fn caller_observes_exactly_one_result_even_when_frames_or_submissions_arrive_late() {
    let tmp = tempfile::tempdir().unwrap();
    let page = tmp.path().join("fixture.html");
    std::fs::write(&page, "<input>").unwrap();
    let terminal = TerminalSession::spawn(
        vec!["cmd.exe".into(), "/d".into(), "/q".into()],
        80,
        24,
        || {},
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel();
    let wake = Wake::new(
        SessionKey {
            name: "form-test".into(),
            id: 1,
        },
        tx,
    );
    let mut panes = Surfaces::default();
    let mut env = Vec::new();
    Source::new(clipboard::Clipboard::default().source(), &wake, &mut env).bind(1, &mut panes);
    let pane = panes.0.get_mut(&1).unwrap();
    let (mut client, first) = request(pane, &terminal, &page);
    // Inject the host boundary, leaving this unit test independent of a desktop.
    pane.host_event(
        &terminal,
        HostEvent::Frame {
            id: first,
            frame: Frame::default(),
        },
    );
    let mut frame = Vec::new();
    panes.snapshots(1, &[], &mut frame);
    assert_eq!(frame[0].id, first);
    let pane = panes.0.get_mut(&1).unwrap();
    let submit = |id| HostEvent::Submitted {
        id,
        value: serde_json::json!({"answer":42}),
    };
    pane.host_event(&terminal, submit(first));
    assert_eq!(
        read(&mut client).into_event().unwrap(),
        serde_json::json!({"answer":42})
    );
    drop(client);
    let (mut next, second) = request(pane, &terminal, &page);
    assert_ne!(first, second);
    pane.host_event(&terminal, submit(first));
    pane.host_event(&terminal, HostEvent::Failed { id: first });
    assert_eq!(pane.form.as_ref().unwrap().document.id, second);
    panes.input(1, second, Input::Cancel, &terminal).unwrap();
    assert!(matches!(read(&mut next),PipeReply::Error{error} if error.contains("cancelled")));
    let pane = panes.0.get_mut(&1).unwrap();
    let (mut last, _) = request(pane, &terminal, &page);
    pane.host_event(&terminal, HostEvent::Exited);
    assert!(matches!(read(&mut last),PipeReply::Error{error} if error.contains("exited")));
}
