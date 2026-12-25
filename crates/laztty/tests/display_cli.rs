#![cfg(all(
    windows,
    feature = "client",
    feature = "server",
    not(feature = "server-bin")
))]

use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_laztty"));
    cmd.env_remove("LAZTTY_LOG_FILE").env("RUST_LOG", "off");
    cmd
}

fn stdin(args: &[&str], input: &[u8]) -> Output {
    let mut child = command()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn display_requires_explicit_raw_output_when_stdout_is_captured() {
    let output = stdin(&["display", "html", "-", "--cols", "8", "--rows", "2"], b"");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--emit"));
}

#[test]
fn display_html_emits_only_chunked_apc_from_stdin() {
    let html = "<p>日本語</p>".repeat(1024);
    let output = stdin(
        &[
            "display", "html", "-", "--cols", "8", "--rows", "2", "--emit",
        ],
        html.as_bytes(),
    );
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let mut data = Vec::new();
    let mut frames = text.split_terminator("\x1b\\").peekable();
    let mut index = 0;
    while let Some(frame) = frames.next() {
        let (header, encoded) = frame
            .strip_prefix("\x1b_O")
            .unwrap()
            .split_once(';')
            .unwrap();
        if index == 0 {
            let id = header
                .strip_prefix("a=T,i=")
                .unwrap()
                .strip_suffix(",c=8,r=2,q=2,m=1")
                .unwrap();
            assert_ne!(id.parse::<u32>().unwrap(), 0);
        } else {
            assert_eq!(
                header,
                if frames.peek().is_some() {
                    "m=1"
                } else {
                    "m=0"
                }
            );
        }
        assert!(encoded.len() <= 4096);
        data.extend(STANDARD.decode(encoded).unwrap());
        index += 1;
    }
    assert!(index > 1);
    assert!(text.ends_with("\x1b\\"));
    assert_eq!(data, html.as_bytes());
}

#[test]
fn display_png_accepts_a_file_without_adding_text_or_line_breaks() {
    // 1x1 PNG.
    let png = STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a/70AAAAASUVORK5CYII=")
        .unwrap();
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&png).unwrap();
    let output = command()
        .args(["display", "image"])
        .arg(file.path())
        .args(["--cols", "3", "--rows", "2", "--emit"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(
        output.stdout,
        format!(
            "\x1b_Ga=T,f=100,t=d,q=2,c=3,r=2,m=0;{}\x1b\\",
            STANDARD.encode(png)
        )
        .into_bytes()
    );
}

#[test]
fn display_rejects_invalid_media_and_dimensions_before_emitting() {
    for (args, data) in [
        (
            vec!["display", "image", "-", "--emit"],
            b"not PNG".as_slice(),
        ),
        (
            vec![
                "display", "html", "-", "--cols", "1", "--rows", "1", "--emit",
            ],
            b"<p>\0</p>",
        ),
        (
            vec![
                "display", "html", "-", "--cols", "1", "--rows", "1", "--emit",
            ],
            b"\xff",
        ),
        (
            vec![
                "display", "html", "-", "--cols", "401", "--rows", "1", "--emit",
            ],
            b"",
        ),
        (vec!["display", "html", "-", "--cols", "1", "--emit"], b""),
        (vec!["display", "image", "-", "--rows", "0", "--emit"], b""),
    ] {
        let output = stdin(&args, data);
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
}
