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
            "display", "html", "-", "--cols", "400", "--rows", "200", "--emit",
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
                .strip_suffix(",c=400,r=200,q=2,m=1")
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
    let encoded = STANDARD.encode(png);
    for (dimensions, header) in [
        (&[][..], ""),
        (&["--cols", "3"][..], ",c=3"),
        (&["--rows", "2"][..], ",r=2"),
        (&["--cols", "3", "--rows", "2"][..], ",c=3,r=2"),
        (&["--cols", "401", "--rows", "201"][..], ",c=401,r=201"),
    ] {
        let output = command()
            .args(["display", "image"])
            .arg(file.path())
            .args(dimensions)
            .arg("--emit")
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(
            output.stdout,
            format!("\x1b_Ga=T,f=100,t=d,q=2{header},m=0;{encoded}\x1b\\").into_bytes()
        );
    }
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
        (
            vec![
                "display", "html", "-", "--cols", "1", "--rows", "201", "--emit",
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

#[test]
fn display_rejects_unreadable_file_before_emitting() {
    let directory = tempfile::tempdir().unwrap();
    for input in [
        directory.path().join("missing.png"),
        directory.path().to_path_buf(),
    ] {
        let output = command()
            .args(["display", "image"])
            .arg(input)
            .arg("--emit")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn display_rejects_one_byte_above_each_input_limit_without_a_partial_transfer() {
    for (kind, args, limit, prefix) in [
        (
            "image",
            &[][..],
            16_u64 << 20,
            b"\x89PNG\r\n\x1a\n".as_slice(),
        ),
        (
            "html",
            &["--cols", "1", "--rows", "1"][..],
            4_u64 << 20,
            b"<p>",
        ),
    ] {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(prefix).unwrap();
        file.as_file().set_len(limit + 1).unwrap();
        let output = command()
            .args(["display", kind])
            .arg(file.path())
            .args(args)
            .arg("--emit")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{kind}");
        assert!(output.stdout.is_empty(), "{kind}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(&format!("input exceeds {limit} bytes")),
            "{kind}: {:?}",
            output.stderr
        );
    }
}
