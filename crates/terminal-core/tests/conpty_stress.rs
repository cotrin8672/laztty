#![cfg(windows)]
//! Temporary diagnostics for the ConPTY resize stall. Not for merge.

use laztty_core::{Frame, TerminalSession, diag};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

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
                .collect::<String>()
        })
        .collect()
}

fn last_line(frame: &Frame) -> usize {
    rows(frame)
        .iter()
        .filter_map(|r| r.trim().strip_prefix("line-")?.parse().ok())
        .max()
        .unwrap_or(0)
}

fn done(frame: &Frame) -> bool {
    rows(frame)
        .iter()
        .skip_while(|s| s.trim() != "line-12000")
        .skip(1)
        .any(|s| s.trim() == "PIPE-READY>")
}

fn processes() -> String {
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "Get-Process cmd,findstr,conhost,OpenConsole -ErrorAction SilentlyContinue | % { '{0}:{1}:{2:N0}ms' -f $_.ProcessName,$_.Id,$_.TotalProcessorTime.TotalMilliseconds }",
        ])
        .output();
    match out {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        Err(e) => format!("powershell failed: {e}"),
    }
}

fn worker_alive(session: &TerminalSession) -> String {
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        scope.spawn(move || {
            let started = Instant::now();
            let result = session.resize(72, 22);
            let _ = tx.send((result.is_ok(), started.elapsed()));
        });
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok((ok, took)) => format!("worker answered ok={ok} in {took:?}"),
            Err(_) => "worker DID NOT answer within 3s (resize call blocked)".into(),
        }
    })
}

fn label() -> String {
    std::env::var("LAZTTY_STRESS_LABEL").unwrap_or_else(|_| "inbox".into())
}

fn iterations() -> usize {
    std::env::var("LAZTTY_STRESS_ITER")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12)
}

/// Returns true when the iteration stalled.
fn one(iteration: usize) -> bool {
    let label = label();
    diag::reset();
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
    if iteration == 0 {
        println!(
            "[{label}] bundled_conpty_loaded={}",
            laztty_core::bundled_conpty_loaded()
        );
    }
    let workload = std::env::var("LAZTTY_STRESS_WORKLOAD").unwrap_or_default();
    let file = std::env::temp_dir().join(format!("laztty-lines-{}.txt", std::process::id()));
    if !file.exists() {
        let text: String = (1..=12000).map(|i| format!("line-{i}\r\n")).collect();
        std::fs::write(&file, text).unwrap();
    }
    let command = match workload.as_str() {
        "type-pipe" => format!(
            "type \"{}\" | findstr line- & prompt PIPE-READY$G\r",
            file.display()
        ),
        "type" => format!("type \"{}\" & prompt PIPE-READY$G\r", file.display()),
        _ => "(for /L %i in (1,1,12000) do @echo line-%i) | findstr line- & prompt PIPE-READY$G\r"
            .into(),
    };
    if iteration == 0 {
        println!("[{label}] workload={workload:?}");
    }
    session.text(&command).unwrap();
    let begin = Instant::now();
    // Resize at different points of the flood, as the real test does after a 250 ms poll.
    let threshold = [1usize, 300, 900, 1600, 2500, 4000][iteration % 6];
    while last_line(&session.snapshot()) < threshold {
        assert!(
            begin.elapsed() < Duration::from_secs(30),
            "[{label}] no output at all"
        );
        let _ = rx.recv_timeout(Duration::from_millis(5));
    }
    let at_resize = last_line(&session.snapshot());
    let resize_started = Instant::now();
    session.resize(72, 22).unwrap();
    let resize_took = resize_started.elapsed();
    let mut last = (0, Instant::now());
    let mut stalled = false;
    loop {
        let frame = session.snapshot();
        if done(&frame) {
            println!(
                "[{label}] #{iteration} ok: resized at line {at_resize} (resize call {resize_took:?}), finished {:?} after resize",
                resize_started.elapsed()
            );
            break;
        }
        let line = last_line(&frame);
        if resize_started.elapsed() > Duration::from_secs(45) {
            println!(
                "[{label}] #{iteration} SLOW: only line {line} 45 s after resize at line {at_resize}; diag: {}",
                diag::report().lines().next().unwrap_or_default()
            );
            break;
        }
        if line != last.0 {
            last = (line, Instant::now());
        } else if last.1.elapsed() > Duration::from_secs(5) {
            stalled = true;
            println!(
                "[{label}] #{iteration} STALL at line {line}: resized at line {at_resize} (resize call {resize_took:?}), {:?} after resize, exited={}, cols={} rows={}",
                resize_started.elapsed(),
                session.exited(),
                frame.cols,
                frame.rows
            );
            println!("  diag t0: {}", diag::report());
            println!("  procs t0: {}", processes());
            std::thread::sleep(Duration::from_secs(2));
            println!("  diag t2: {}", diag::report());
            println!("  procs t2: {}", processes());
            println!("  {}", worker_alive(&session));
            println!(
                "  screen tail: {:?}",
                rows(&session.snapshot())
                    .iter()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
            );
            // Does another resize or input wake ConPTY?
            let _ = session.resize(80, 22);
            std::thread::sleep(Duration::from_secs(4));
            let after = last_line(&session.snapshot());
            println!(
                "  after resize to 80x22: line {after} (was {line}); diag: {}",
                diag::report()
            );
            if after == line {
                let _ = session.text("\r");
                std::thread::sleep(Duration::from_secs(4));
                println!(
                    "  after Enter: line {}; diag: {}",
                    last_line(&session.snapshot()),
                    diag::report()
                );
            }
            break;
        }
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }
    session.shutdown();
    stalled
}

#[test]
#[ignore = "ConPTY stall diagnostics"]
fn stress_in_process() {
    let load: usize = std::env::var("LAZTTY_STRESS_LOAD")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for _ in 0..load {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut x = 0u64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
            }
        });
    }
    println!("[{}] load threads={load}", label());
    let mut stalls = 0;
    let n = iterations();
    for i in 0..n {
        if one(i) {
            stalls += 1;
            if stalls >= 4 {
                break;
            }
        }
    }
    println!("[{}] SUMMARY stalls={stalls} of up to {n}", label());
}

#[test]
#[ignore = "ConPTY stall diagnostics"]
fn stress_bundled() {
    let Some(dir) = std::env::var_os("LAZTTY_CONPTY_DIR") else {
        println!("LAZTTY_CONPTY_DIR not set");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let copy = temp.path().join(exe.file_name().unwrap());
    std::fs::copy(&exe, &copy).unwrap();
    for name in ["conpty.dll", "OpenConsole.exe"] {
        std::fs::copy(
            std::path::Path::new(&dir).join(name),
            temp.path().join(name),
        )
        .unwrap();
    }
    let status = Command::new(&copy)
        .args([
            "--ignored",
            "--exact",
            "stress_in_process",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("LAZTTY_STRESS_LABEL", "bundled")
        .status()
        .unwrap();
    println!("bundled child exited {status}");
}
