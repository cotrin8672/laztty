#![cfg(windows)]

use laztty_surface::{CellRect, PIPE_ENV, PROTOCOL_VERSION, ServerEvent, SurfaceServer, TOKEN_ENV};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use tempfile::TempDir;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

struct Fixture {
    server: SurfaceServer,
    events: mpsc::Receiver<ServerEvent>,
    directory: TempDir,
    html: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let (tx, events) = mpsc::channel();
        let server = SurfaceServer::start(move |event| {
            let _ = tx.send(event);
        })
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let html = Path::new("built assets").join("入力 #1.html");
        fs::create_dir(directory.path().join(html.parent().unwrap())).unwrap();
        fs::write(directory.path().join(&html), "<p>日本語</p>").unwrap();
        Self {
            server,
            events,
            directory,
            html,
        }
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_laztty-view"));
        command
            .envs(self.server.child_env())
            .current_dir(self.directory.path())
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn open(&self) -> Child {
        self.cli().arg(&self.html).spawn().unwrap()
    }

    fn next(&self) -> ServerEvent {
        self.events.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn env(&self, name: &str) -> String {
        self.server
            .child_env()
            .into_iter()
            .find(|(key, _)| key == name)
            .unwrap()
            .1
    }

    fn pipe(&self) -> BufReader<File> {
        BufReader::new(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.env(PIPE_ENV))
                .unwrap(),
        )
    }
}

fn send(pipe: &mut BufReader<File>, value: Value) {
    writeln!(pipe.get_mut(), "{value}").unwrap();
}

fn reply(pipe: &mut BufReader<File>) -> Value {
    let mut line = String::new();
    pipe.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn cli_resolves_path_in_caller_and_prints_one_unicode_json_line() {
    let f = Fixture::new();
    let child = f
        .cli()
        .args(["--row", "3", "--col", "4", "--rows", "6", "--cols", "9"])
        .arg(&f.html)
        .spawn()
        .unwrap();
    let ServerEvent::Open {
        owner,
        html,
        rect,
        reply,
    } = f.next()
    else {
        panic!("expected a CLI open event");
    };
    assert_eq!(html, f.directory.path().join(&f.html));
    assert_eq!(
        rect,
        CellRect {
            row: 3,
            col: 4,
            rows: 6,
            cols: 9,
        }
    );
    let event = json!({"text":"日本語 🚃", "note":"first\nsecond"});
    reply.complete(Ok(event.clone()));
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, format!("{event}\n").as_bytes());
    assert!(matches!(f.next(), ServerEvent::Disconnected { owner: id } if id == owner));
}

#[test]
fn owner_death_releases_surface_and_late_results_are_isolated() {
    let f = Fixture::new();
    let mut first = f.open();
    let ServerEvent::Open {
        owner, reply: late, ..
    } = f.next()
    else {
        panic!("expected the first open event");
    };
    first.kill().unwrap();
    first.wait().unwrap();
    assert!(matches!(f.next(), ServerEvent::Disconnected { owner: id } if id == owner));

    let second = f.open();
    let ServerEvent::Open {
        owner: another,
        reply,
        ..
    } = f.next()
    else {
        panic!("expected the second open event");
    };
    assert_ne!(owner, another);
    late.complete(Ok(json!("stale")));
    reply.complete(Err("pane busy".into()));
    let output = second.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("pane busy"));
    assert!(matches!(f.next(), ServerEvent::Disconnected { owner: id } if id == another));
}

#[test]
fn invalid_authentication_and_open_do_not_reach_ui() {
    let f = Fixture::new();
    let mut pipe = f.pipe();
    send(
        &mut pipe,
        json!({"v":PROTOCOL_VERSION,"op":"hello","token":"invalid"}),
    );
    assert_eq!(reply(&mut pipe)["ok"], false);

    for (html, rows) in [(f.html.clone(), 6), (f.directory.path().join(&f.html), 0)] {
        let mut pipe = f.pipe();
        send(
            &mut pipe,
            json!({"v":PROTOCOL_VERSION,"op":"hello","token":f.env(TOKEN_ENV)}),
        );
        assert_eq!(reply(&mut pipe)["ok"], true);
        send(
            &mut pipe,
            json!({
                "v":PROTOCOL_VERSION, "op":"open", "html":html,
                "rect":{"row":0,"col":0,"rows":rows,"cols":1}
            }),
        );
        assert_eq!(reply(&mut pipe)["ok"], false);
    }

    assert!(f.events.try_recv().is_err());
}
