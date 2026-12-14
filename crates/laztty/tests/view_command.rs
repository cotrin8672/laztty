#![cfg(windows)]

// Exercise the real process, including console attachment, NDJSON and the exit code.
// The socket peer can also send deliberately out-of-order or unrelated notifications.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use tempfile::TempDir;
use uds_windows::{UnixListener, UnixStream};
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS};

const INSTANCE: &str = "1234567890abcdef1234567890abcdef";
const FILE: &str = "入力 #1.html";
const WAIT: Duration = Duration::from_secs(10);

struct Pane {
    listener: UnixListener,
    root: TempDir,
}

impl Pane {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("built assets")).unwrap();
        fs::write(root.path().join("built assets").join(FILE), "<p>日本語</p>").unwrap();
        let listener = UnixListener::bind(root.path().join("pane.sock")).unwrap();
        Self { root, listener }
    }

    fn process(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(self.root.path())
            .env("ORZMA_SOCK", self.root.path().join("pane.sock"))
            .env("ORZMA_TOKEN", "pane-token")
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn command(&self) -> Command {
        let mut cli = self.process(env!("CARGO_BIN_EXE_laztty"));
        cli.arg("view").arg(format!("built assets/{FILE}"));
        cli
    }

    fn open(&self) -> (Child, BufReader<UnixStream>) {
        self.accept(self.command().spawn().unwrap())
    }

    fn accept(&self, child: Child) -> (Child, BufReader<UnixStream>) {
        let listener = self.listener.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(listener.accept());
        });
        let (stream, _) = rx.recv_timeout(WAIT).unwrap().unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let mut socket = BufReader::new(stream);
        assert_eq!(
            read(&mut socket),
            json!({"op":"hello", "token":"pane-token"})
        );
        let mut registration = read(&mut socket);
        // PowerShell expands 8.3 path components in the working directory.
        let root = registration["root"].take();
        let path = std::path::Path::new(root.as_str().unwrap());
        assert!(path.is_absolute());
        assert_eq!(
            fs::canonicalize(path).unwrap(),
            fs::canonicalize(self.root.path().join("built assets")).unwrap()
        );
        assert_eq!(
            registration,
            json!({"op":"register", "kind":"dir", "root":null, "entry":FILE})
        );
        (child, socket)
    }
}

fn read(socket: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    socket.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn prints_one_json_line_for_its_first_submit_and_releases_only_that_registration() {
    let pane = Pane::new();
    for value in [
        json!({"text":"日本語 🚃", "note":"first\nsecond"}),
        json!(false),
        json!(0),
        Value::Null,
    ] {
        let (child, mut socket) = pane.open();
        let mut batch = String::new();
        for message in [
            json!({"ok":true, "handle":"form", "instance":INSTANCE}),
            json!({"op":"compositing", "instance":INSTANCE, "active":true}),
            json!({"op":"event", "handle":"other", "event":"submit", "payload":1}),
            json!({"op":"event", "handle":"form", "event":"change", "payload":2}),
            json!({"op":"event", "handle":"form", "event":"submit", "payload":value}),
            json!({"op":"event", "handle":"form", "event":"submit", "payload":3}),
        ] {
            batch.push_str(&format!("{message}\n"));
        }
        socket.get_mut().write_all(batch.as_bytes()).unwrap();
        assert_eq!(
            read(&mut socket),
            json!({"op":"unmount","instance":INSTANCE})
        );
        assert_eq!(
            read(&mut socket),
            json!({"op":"unregister","handle":"form"})
        );
        drop(socket);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
    }
}

#[test]
fn interrupted_or_refused_registration_never_produces_a_result() {
    let pane = Pane::new();
    let (mut first, socket) = pane.open();
    first.kill().unwrap();
    first.wait().unwrap();
    drop(socket);
    let (second, mut socket) = pane.open();
    writeln!(
        socket.get_mut(),
        "{}",
        json!({"ok":false, "error":"owner_gone"})
    )
    .unwrap();
    let output = second.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("owner_gone"));

    let (third, mut socket) = pane.open();
    writeln!(
        socket.get_mut(),
        "{}",
        json!({"ok":true,"handle":"form","instance":INSTANCE})
    )
    .unwrap();
    drop(socket);
    let output = third.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn refuses_invalid_dimensions_and_missing_pane_before_registration() {
    let pane = Pane::new();
    for command in [
        pane.command().args(["--cols", "401"]),
        pane.command().env_remove("ORZMA_SOCK"),
        pane.command().creation_flags(DETACHED_PROCESS),
    ] {
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    pane.listener.set_nonblocking(true).unwrap();
    assert_eq!(
        pane.listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn powershell_waits_for_submit_and_preserves_unicode_with_redirection() {
    let pane = Pane::new();
    for script in [
        r#"& $env:BIN view $env:FORM"#,
        r#"$x = & $env:BIN view $env:FORM; $x"#,
        r#"& $env:BIN view $env:FORM | ConvertFrom-Json | ConvertTo-Json -EscapeHandling EscapeNonAscii -Compress"#,
        r#"& $env:BIN view $env:FORM > form.out; Get-Content -Raw -Encoding UTF8 form.out"#,
    ] {
        // A GUI-subsystem image returns immediately and leaves LASTEXITCODE unchanged.
        let command = format!("$LASTEXITCODE = 99; {script}; exit $LASTEXITCODE");
        let child = pane
            .process("pwsh")
            .args(["-NoLogo", "-NoProfile", "-Command", &command])
            .env("BIN", env!("CARGO_BIN_EXE_laztty"))
            .env("FORM", format!("built assets/{FILE}"))
            .spawn()
            .unwrap();
        let (child, mut socket) = pane.accept(child);
        let value = json!({"text":"日本語 🚃"});
        for message in [
            json!({"ok":true, "handle":"form", "instance":INSTANCE}),
            json!({"op":"compositing", "instance":INSTANCE, "active":true}),
            json!({"op":"event", "handle":"form", "event":"submit", "payload":value}),
        ] {
            writeln!(socket.get_mut(), "{message}").unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{script}: {output:?}"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            value,
            "{script}"
        );
    }
}
