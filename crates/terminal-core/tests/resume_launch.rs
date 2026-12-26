#![cfg(windows)]

use laztty_core::{ColorOutput, LauncherEnvironment, TerminalHooks, TerminalSession};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

fn launch(
    image: &Path,
    argv: &[&str],
    cwd: &Path,
) -> anyhow::Result<(TerminalSession, mpsc::Receiver<()>)> {
    let (tx, rx) = mpsc::channel();
    let entries = [
        ("SystemRoot".into(), std::env::var("SystemRoot")?),
        ("LAZTTY_ARGV_CHILD".into(), "1".into()),
    ];
    let session = TerminalSession::spawn_from_launcher(
        argv.iter().map(|s| s.to_string()).collect(),
        (120, 20),
        (8, 16),
        ColorOutput::Auto,
        cwd,
        LauncherEnvironment {
            entries: &entries,
            resume_token: None,
            resume_image: Some(image),
        },
        TerminalHooks {
            notify: move |_| {
                let _ = tx.send(());
            },
            clipboard: None,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            frame_mode: laztty_core::FrameMode::OnDemand,
            offline_orzma_apc: false,
        },
    )?;
    Ok((session, rx))
}

#[test]
fn exact_image_preserves_original_name() {
    let argv = [
        "別名 with spaces.exe",
        "--exact",
        "exact_image_preserves_original_name",
    ];
    if std::env::var_os("LAZTTY_ARGV_CHILD").is_some() {
        assert!(std::env::args().eq(argv));
        std::fs::write("argv-ok", b"ok").unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (session, rx) = launch(&std::env::current_exe().unwrap(), &argv, dir.path()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !session.exited() {
        assert!(Instant::now() < deadline, "resume child timed out");
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read(dir.path().join("argv-ok")).unwrap(), b"ok");
}

struct Audit;
static EXPOSED: AtomicBool = AtomicBool::new(false);
const MARKER: &str = "redaction-fixture";

impl log::Log for Audit {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        if record.args().to_string().contains(MARKER) {
            EXPOSED.store(true, Ordering::Relaxed);
        }
    }
    fn flush(&self) {}
}

#[test]
fn failed_resume_omits_image_cwd_and_arguments_from_errors_and_logs() {
    log::set_logger(&Audit).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let dir = tempfile::Builder::new().prefix(MARKER).tempdir().unwrap();
    let image = dir.path().join("missing.exe");
    for (exe, arg) in [
        (image.as_path(), "redaction-fixture-argument"),
        (image.as_path(), "redaction-fixture\0invalid"),
        (Path::new("redaction-fixture.exe"), "rejected"),
    ] {
        let error = launch(exe, &["redaction-fixture-program", arg], dir.path())
            .err()
            .expect("invalid launch must fail");
        assert!(!format!("{error:#}").contains(MARKER));
        assert!(!format!("{error:?}").contains(MARKER));
    }
    assert!(!EXPOSED.load(Ordering::Relaxed));
}
