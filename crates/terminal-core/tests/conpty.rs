#![cfg(windows)]

use laztty_core::{Frame, Key, Modifiers, TerminalSession};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn wait(
    session: &TerminalSession,
    wake: &mpsc::Receiver<()>,
    predicate: impl Fn(&Frame) -> bool,
) -> Frame {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let frame = session.snapshot();
        if predicate(&frame) {
            return frame;
        }
        if Instant::now() >= deadline {
            panic!(
                "terminal state timed out (exited={}): {:?}",
                session.exited(),
                rows(&frame)
            );
        }
        let _ = wake.recv_timeout(Duration::from_millis(250));
    }
}

fn rows(frame: &Frame) -> Vec<String> {
    frame
        .cells
        .chunks(frame.cols.into())
        .map(|row| {
            row.iter()
                .map(|cell| {
                    if cell.text.is_empty() {
                        " "
                    } else {
                        cell.text.as_str()
                    }
                })
                .collect()
        })
        .collect()
}

#[test]
fn shell_input_resize_and_clean_exit() {
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn(
        vec!["cmd.exe".into(), "/d".into(), "/q".into()],
        90,
        25,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    session.resize(70, 20).unwrap();
    session.write(b"echo laztty-%COMPUTERNAME%\r").unwrap();
    let marker = format!("laztty-{}", std::env::var("COMPUTERNAME").unwrap());
    let frame = wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains(&marker))
    });
    assert_eq!((frame.cols, frame.rows, frame.cells.len()), (70, 20, 1400));
    session.write(b"exit\r").unwrap();
    wait(&session, &rx, |_| session.exited());
}

/// Run explicitly on developer machines that have Neovim in PATH.
#[test]
#[ignore = "requires nvim.exe"]
fn edit_in_neovim() {
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn(
        vec![
            "nvim.exe".into(),
            "--clean".into(),
            "-n".into(),
            "-i".into(),
            "NONE".into(),
        ],
        80,
        24,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    wait(&session, &rx, |f| {
        rows(f)
            .iter()
            .any(|s| s.contains("NVIM") || s.contains("Nvim"))
    });
    session.text("i日本語 café┌─┐").unwrap();
    session.paste("🙂").unwrap();
    wait(&session, &rx, |f| {
        rows(f)
            .iter()
            .any(|line| line.replace(' ', "").contains("日本語café┌─┐🙂"))
    });
    session.key(Key::Escape, Modifiers::default()).unwrap();
    wait(&session, &rx, |f| {
        !rows(f).iter().any(|s| s.contains("-- INSERT --"))
    });
    session.write(b":qa!\r").unwrap();
    wait(&session, &rx, |_| session.exited());
}

#[test]
#[ignore = "requires nu.exe"]
fn nushell_typed_and_pasted_symbols() {
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn(
        vec!["nu".into(), "-n".into(), "--no-history".into()],
        100,
        24,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    // Wait for Reedline's first prompt before sending keystrokes.
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains('>') || s.contains('❯'))
    });
    let file = std::env::temp_dir().join(format!("laztty-nu-input-{}.txt", std::process::id()));
    let marker = "┌────┐🙂🙂🙂e\u{301}𠮷👨‍👩‍👧‍👦👩🏽‍💻👍🏽🇯🇵☀️♥︎1️⃣ｶカＡ";
    session.text("'").unwrap();
    for c in marker.chars() {
        session.text(&c.to_string()).unwrap();
    }
    session.paste(marker).unwrap();
    session
        .text(&format!("' | save -f '{}'", file.display()))
        .unwrap();
    session.write(b"\r").unwrap();
    wait(&session, &rx, |_| {
        std::fs::metadata(&file).is_ok_and(|m| m.len() > 0)
    });
    let saved = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    assert_eq!(saved, marker.repeat(2));
    session.write(b"exit\r").unwrap();
    wait(&session, &rx, |_| session.exited());
}

#[test]
fn unicode_output_from_windows_powershell() {
    let (tx, rx) = mpsc::channel();
    let text = "e\u{301}|𠮷|🙂|👨‍👩‍👧‍👦|👩🏽‍💻|👍🏽|🇯🇵|☀️|♥︎|1️⃣|ｶ|カ|Ａ|";
    let command = format!(
        "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [Console]::Write('{text}'); [Console]::ReadLine() | Out-Null"
    );
    let session = TerminalSession::spawn(
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-Command".into(),
            command,
        ],
        80,
        12,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    let frame = wait(&session, &rx, |f| f.cells.iter().any(|c| c.text == "Ａ"));
    let spans: Vec<_> = frame
        .cells
        .iter()
        .filter(|c| !c.wide_spacer && !c.text.is_empty())
        .map(|c| c.text.as_str())
        .collect();
    assert_eq!(spans.join(""), text);
    for cluster in text.split('|').filter(|c| !c.is_empty()) {
        assert!(
            spans.contains(&cluster),
            "ConPTY split {cluster:?}: {spans:?}"
        );
    }
    session.key(Key::Enter, Modifiers::default()).unwrap();
    wait(&session, &rx, |_| session.exited());
}

#[test]
#[ignore = "requires bat.exe"]
fn bat_color_policy_in_child_pty() {
    use laztty_core::ColorOutput;
    const SCENARIO: &str = "LAZTTY_TEST_BAT_COLOR_SCENARIO";
    let Ok(scenario) = std::env::var(SCENARIO) else {
        // Cargo may run unrelated tests in parallel. Set the launcher's
        // environment on a fresh test process for each scenario.
        for (name, term, no_color) in [
            ("auto-launcher", "DuMb", true),
            ("auto-no-color", "xterm", true),
            ("always", "xterm", true),
            ("never", "xterm", false),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "bat_color_policy_in_child_pty",
                    "--ignored",
                    "--nocapture",
                ])
                .env(SCENARIO, name)
                .env("TERM", term)
                .env_remove("CLICOLOR_FORCE")
                .env_remove("FORCE_COLOR")
                .env_remove("BAT_OPTS")
                .env_remove("NO_COLOR");
            if no_color {
                child.env("NO_COLOR", "1");
            }
            let result = child.output().unwrap();
            assert!(
                result.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        return;
    };
    let mode = match scenario.as_str() {
        "always" => ColorOutput::Always,
        "never" => ColorOutput::Never,
        _ => ColorOutput::Auto,
    };
    let (tx, rx) = mpsc::channel();
    let path = std::env::temp_dir().join(format!("laztty-bat-{}.rs", std::process::id()));
    std::fs::write(&path, "fn main() { let value = 42; }\n").unwrap();
    let session = TerminalSession::spawn_with_color(
        vec![
            "bat.exe".into(),
            "--no-config".into(),
            "--style=plain".into(),
            "--paging=never".into(),
            path.to_str().unwrap().into(),
        ],
        80,
        12,
        mode,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    wait(&session, &rx, |_| session.exited());
    let frame = session.snapshot();
    std::fs::remove_file(path).unwrap();
    assert!(
        rows(&frame).iter().any(|r| r.contains("let value = 42")),
        "{:?}",
        rows(&frame)
    );
    let colorful = frame
        .cells
        .iter()
        .any(|cell| !cell.text.is_empty() && cell.fg != frame.default_fg);
    assert_eq!(
        colorful,
        matches!(scenario.as_str(), "always" | "auto-launcher")
    );
}
