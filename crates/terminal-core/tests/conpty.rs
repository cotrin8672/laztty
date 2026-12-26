#![cfg(windows)]

use laztty_core::{Frame, Key, Modifiers, TerminalSession};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

const WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Serialize in-process ConPTY tests so instrumented runs (such as
/// `cargo-llvm-cov` on hosted runners) do not spawn 5 concurrent `conhost.exe`
/// + `cmd.exe`/`powershell.exe` trees competing for the same 4 vCPUs.
static CONPTY_TEST_LOCK: Mutex<()> = Mutex::new(());

fn serialize_conpty() -> MutexGuard<'static, ()> {
    CONPTY_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn wait(
    session: &TerminalSession,
    wake: &mpsc::Receiver<()>,
    predicate: impl Fn(&Frame) -> bool,
) -> Frame {
    let deadline = Instant::now() + WAIT_TIMEOUT;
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

/// Wait for a long output stream. Fail only when it stops advancing.
///
/// A saturated runner can slow the console host's output by two orders of
/// magnitude, so a fixed deadline for the whole stream fails while the shell is
/// still responsive. A stream that stops advancing for 30 s is a real stall.
/// Even a stream that keeps advancing fails after 120 s, so the job cannot hang.
fn wait_while_advancing(
    session: &TerminalSession,
    wake: &mpsc::Receiver<()>,
    progress: impl Fn(&Frame) -> usize,
    predicate: impl Fn(&Frame) -> bool,
) -> Frame {
    let mut last = 0;
    let limit = Instant::now() + Duration::from_secs(120);
    let mut deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        let frame = session.snapshot();
        if predicate(&frame) {
            return frame;
        }
        let now = Instant::now();
        let reached = progress(&frame);
        if reached > last {
            last = reached;
            deadline = now + WAIT_TIMEOUT;
        }
        if now >= deadline || now >= limit {
            panic!(
                "terminal output stopped advancing for {} s or ran past 120 s (exited={}): {:?}",
                WAIT_TIMEOUT.as_secs(),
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
fn direct_launch_strips_resume_token_even_after_overrides() {
    let _guard = serialize_conpty();
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn_with_hooks(
        vec![
            "cmd.exe".into(),
            "/d".into(),
            "/c".into(),
            "if defined OSC7577_TOKEN (echo INHERITED) else (echo STRIPPED)".into(),
        ],
        (80, 6),
        (8, 16),
        laztty_core::ColorOutput::Auto,
        &std::env::current_dir().unwrap(),
        &[("oSc7577_ToKeN", Some("inherited"))],
        laztty_core::TerminalHooks {
            notify: move |_| {
                let _ = tx.send(());
            },
            clipboard: None,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            frame_mode: laztty_core::FrameMode::Cache,
            offline_orzma_apc: false,
        },
    )
    .unwrap();
    let frame = wait(&session, &rx, |frame| {
        rows(frame)
            .iter()
            .any(|s| matches!(s.trim(), "STRIPPED" | "INHERITED"))
    });
    assert!(rows(&frame).iter().any(|s| s.trim() == "STRIPPED"));
}

#[test]
fn server_launch_uses_the_creators_path_and_environment() {
    let _conpty_guard = serialize_conpty();
    use laztty_core::{ColorOutput, TerminalHooks};
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let shell = std::env::var_os("COMSPEC").unwrap();
    std::fs::copy(shell, bin.join("fixture-shell.exe")).unwrap();
    let env = vec![
        ("Path".into(), "bin".into()),
        ("PATHEXT".into(), ".EXE".into()),
        ("SystemRoot".into(), std::env::var("SystemRoot").unwrap()),
        ("LAZTTY_FIXTURE".into(), "CALLER".into()),
        ("oSc7577_ToKeN".into(), "inherited".into()),
        ("TERM".into(), "dumb".into()),
    ];
    let (tx, rx) = mpsc::channel();
    let spawn = |program: &str| {
        let tx = tx.clone();
        TerminalSession::spawn_from_launcher(
            vec![
                program.into(),
                "/d".into(),
                "/c".into(),
                "if not defined USERPROFILE if not defined OSC7577_TOKEN echo %LAZTTY_FIXTURE%-%TERM%".into(),
            ],
            (80, 6),
            (8, 16),
            ColorOutput::Auto,
            root.path(),
            laztty_core::LauncherEnvironment { entries: &env, resume_token: None, resume_image: None },
            TerminalHooks {
                notify: move |_| {
                    let _ = tx.send(());
                },
                clipboard: None,
                kitty_graphics: Default::default(),
                terminal_settings: Default::default(),
            frame_mode: laztty_core::FrameMode::Cache,
            offline_orzma_apc: false,
            },
        )
    };
    let session = spawn("fixture-shell").unwrap();
    wait(&session, &rx, |frame| {
        rows(frame)
            .iter()
            .any(|row| row.contains("CALLER-xterm-256color"))
    });
    assert!(
        spawn("cmd.exe").is_err(),
        "server PATH leaked into command resolution"
    );
}

#[test]
#[ignore = "requires nvim.exe"]
fn neovim_receives_alt_letter_and_control_space() {
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn(
        [
            "nvim.exe",
            "--clean",
            "-n",
            "-i",
            "NONE",
            "-c",
            "inoremap <M-x> ALT_OK",
            "-c",
            "inoremap <C-Space> CTRL_OK",
            "-c",
            "startinsert",
        ]
        .map(String::from)
        .into(),
        80,
        12,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains("-- INSERT --"))
    });
    session.text("\x1bx").unwrap();
    session
        .key(
            Key::Space,
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        )
        .unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains("ALT_OKCTRL_OK"))
    });
}

#[test]
fn piped_output_resize_and_scrollback_keep_the_shell_responsive() {
    let _conpty_guard = serialize_conpty();
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn(
        vec!["cmd.exe".into(), "/d".into(), "/q".into()],
        80,
        18,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    // `type` writes the file in large blocks. Echoing each line from a loop made
    // cmd and the console host hand off 12000 small writes, which crawl when
    // other tests keep every core busy.
    let dir = tempfile::tempdir().unwrap();
    let lines = dir.path().join("lines.txt");
    let text: String = (1..=12000).map(|i| format!("line-{i}\r\n")).collect();
    std::fs::write(&lines, text).unwrap();
    session
        .text(&format!(
            "type \"{}\" | findstr line- & prompt PIPE-READY$G\r",
            lines.display()
        ))
        .unwrap();
    let numbered_line = |line: &str| line.trim().strip_prefix("line-")?.parse::<usize>().ok();
    let last_line = |f: &Frame| {
        rows(f)
            .iter()
            .filter_map(|line| numbered_line(line))
            .max()
            .unwrap_or(0)
    };
    wait(&session, &rx, |f| last_line(f) > 0);
    session.resize(72, 22).unwrap();
    // The final numbered row can appear before its newline. Wait for cmd's
    // next prompt so the pipe cannot add history between the two snapshots.
    wait_while_advancing(&session, &rx, last_line, |f| {
        rows(f)
            .iter()
            .skip_while(|s| s.trim() != "line-12000")
            .skip(1)
            .any(|s| s.trim() == "PIPE-READY>")
    });
    session.scroll(20000);
    let old = session.snapshot();
    // Ghostty evicts a page at a time. Its reported history depth, rather
    // than the requested retention limit, determines the oldest visible row.
    assert!((9000..=10000).contains(&old.scroll_offset));
    let oldest = rows(&old)
        .first()
        .and_then(|line| numbered_line(line))
        .unwrap();
    assert!(
        (12000 - old.scroll_offset - usize::from(old.rows)..=12000 - old.scroll_offset)
            .contains(&oldest)
    );
    session.scroll(-1);
    let next = session.snapshot();
    assert_eq!(next.scroll_offset, old.scroll_offset - 1);
    assert_eq!(
        rows(&next).first().and_then(|line| numbered_line(line)),
        Some(oldest + 1)
    );
    session.text("echo READY-%COMPUTERNAME%\r").unwrap();
    let marker = format!("READY-{}", std::env::var("COMPUTERNAME").unwrap());
    let end = wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.trim() == marker)
    });
    assert_eq!((end.cols, end.rows, end.scroll_offset), (72, 22, 0));
    session.text("exit\r").unwrap();
    wait(&session, &rx, |_| session.exited());
}

#[test]
fn shell_input_resize_and_clean_exit() {
    let _conpty_guard = serialize_conpty();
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

const INTERRUPT_FIXTURE: &str = "LAZTTY_TEST_INTERRUPT_FIXTURE";

#[test]
#[ignore = "launched by the foreground interrupt test"]
fn interrupt_foreground_fixture() {
    if std::env::var_os(INTERRUPT_FIXTURE).is_some() {
        // The leading newline separates the readiness line from libtest's prefix.
        println!("\nPID={}\nBUSYCHILD", std::process::id());
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn terminal_root_matches_the_process_reporting_from_its_own_pty() {
    let _conpty_guard = serialize_conpty();
    let (tx, rx) = mpsc::channel();
    let session = TerminalSession::spawn_with_hooks(
        vec![
            std::env::current_exe().unwrap().to_str().unwrap().into(),
            "--ignored".into(),
            "--exact".into(),
            "interrupt_foreground_fixture".into(),
            "--nocapture".into(),
        ],
        (100, 12),
        (0, 0),
        laztty_core::ColorOutput::Auto,
        &std::env::current_dir().unwrap(),
        &[(INTERRUPT_FIXTURE, Some("1"))],
        laztty_core::TerminalHooks {
            notify: move |_| {
                let _ = tx.send(());
            },
            clipboard: None,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            frame_mode: laztty_core::FrameMode::Cache,
            offline_orzma_apc: false,
        },
    )
    .unwrap();
    let frame = wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.trim() == "BUSYCHILD")
    });
    let reported = rows(&frame)
        .iter()
        .find_map(|row| row.trim().strip_prefix("PID=")?.parse::<u32>().ok())
        .unwrap();
    assert_eq!(session.root_process_id(), Some(reported));
}

#[test]
fn ctrl_c_interrupts_a_foreground_program_and_shell_remains_usable() {
    let _conpty_guard = serialize_conpty();
    use laztty_core::{ColorOutput, TerminalEvent, TerminalHooks};

    let (tx, rx) = mpsc::channel();
    let executable = std::env::current_exe().unwrap();
    let session = TerminalSession::spawn_with_hooks(
        ["cmd.exe", "/d", "/q", "/k", "prompt INTERRUPT$G"]
            .map(str::to_owned)
            .into(),
        (100, 24),
        (0, 0),
        ColorOutput::Auto,
        &std::env::current_dir().unwrap(),
        &[(INTERRUPT_FIXTURE, Some(executable.to_str().unwrap()))],
        TerminalHooks {
            notify: move |event| {
                if matches!(event, TerminalEvent::Output) {
                    let _ = tx.send(());
                }
            },
            clipboard: None,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            frame_mode: laztty_core::FrameMode::Cache,
            offline_orzma_apc: false,
        },
    )
    .unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.trim() == "INTERRUPT>")
    });
    session
        .text(&format!(
            "\"%{INTERRUPT_FIXTURE}%\" --ignored --exact interrupt_foreground_fixture --nocapture"
        ))
        .unwrap();
    session.key(Key::Enter, Modifiers::default()).unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.trim() == "BUSYCHILD")
    });
    session.text("\u{3}").unwrap();
    wait(&session, &rx, |f| {
        rows(f)
            .iter()
            .skip_while(|s| s.trim() != "BUSYCHILD")
            .skip(1)
            .any(|s| s.trim() == "INTERRUPT>")
    });
    session.text("echo DONE-%COMPUTERNAME%\r").unwrap();
    let marker = format!("DONE-{}", std::env::var("COMPUTERNAME").unwrap());
    wait(&session, &rx, |f| {
        rows(f).iter().any(|line| line.trim() == marker)
    });
}

#[test]
#[ignore = "requires nu on PATH"]
fn interrupt_preserves_configured_nushell_through_path_launchers() {
    let (tx, rx) = mpsc::channel();
    let nu = std::env::var("LAZTTY_TEST_NU_PATH").unwrap_or_else(|_| "nu".into());
    let session = TerminalSession::spawn(vec![nu, "--no-history".into()], 100, 24, move || {
        let _ = tx.send(());
    })
    .unwrap();
    wait(&session, &rx, |f| {
        f.cursor.is_some()
            && rows(f)
                .iter()
                .any(|s| s.contains('>') || s.contains('❯') || s.contains('❱'))
    });
    session
        .text("print ('LAZTTY' + 'RUNNING'); sleep 30sec\r")
        .unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.trim() == "LAZTTYRUNNING")
    });
    session.text("\u{3}").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!session.exited(), "pane ended after interrupt");
    session.text("print ('LAZTTY' + 'ALIVE')\r").unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.trim() == "LAZTTYALIVE")
    });
    session.text("exit\r").unwrap();
    wait(&session, &rx, |_| session.exited());
}

#[test]
#[ignore = "requires nu.exe"]
fn nushell_multiline_paste_keeps_the_prompt_and_waits_for_enter() {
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
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains('>') || s.contains('❯'))
    });
    let file = std::env::temp_dir().join(format!("laztty-nu-multiline-{}.txt", std::process::id()));
    session.text("let value = ").unwrap();
    let f = file.display();
    session
        .paste(&format!(
            "'first\r\nsecond'; $value | save -f '{f}';\r\n'next' | ignore"
        ))
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !file.exists(),
        "paste submitted the first line, bracketed_paste={}",
        session.modes().bracketed_paste
    );
    session.key(Key::Enter, Modifiers::default()).unwrap();
    wait(&session, &rx, |_| {
        std::fs::metadata(&file).is_ok_and(|f| f.len() > 0)
    });
    let saved = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    assert_eq!(saved.replace("\r\n", "\n"), "first\nsecond");
}

#[test]
#[ignore = "requires nvim.exe"]
fn neovim_multiline_paste_preserves_crlf_content_and_indent() {
    let (tx, rx) = mpsc::channel();
    let file =
        std::env::temp_dir().join(format!("laztty-nvim-multiline-{}.txt", std::process::id()));
    let session = TerminalSession::spawn(
        vec![
            "nvim.exe".into(),
            "--clean".into(),
            "-i".into(),
            "NONE".into(),
            "-n".into(),
            "-c".into(),
            "set autoindent".into(),
            "-c".into(),
            "startinsert".into(),
            file.to_str().unwrap().into(),
        ],
        90,
        24,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains("-- INSERT --"))
    });
    session.text("prefix:").unwrap();
    session.paste("\r\n  first\r\n  𠮷\r\nlast").unwrap();
    wait(&session, &rx, |f| {
        rows(f).iter().any(|s| s.contains("last"))
    });
    session.key(Key::Escape, Modifiers::default()).unwrap();
    wait(&session, &rx, |f| {
        !rows(f).iter().any(|s| s.contains("-- INSERT --"))
    });
    session.text(":wq\r").unwrap();
    wait(&session, &rx, |_| session.exited());
    let saved = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    assert_eq!(
        saved.replace("\r\n", "\n"),
        "prefix:\n  first\n  𠮷\nlast\n"
    );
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
    let _conpty_guard = serialize_conpty();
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
