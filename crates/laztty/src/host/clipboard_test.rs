use super::win32::wide;
use crate::clipboard::{get as get_clipboard, set as set_clipboard};
use laztty_core::TerminalSession;
use std::{
    io::{self, BufRead, Write},
    ptr::{null, null_mut},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};

#[test]
#[ignore = "creates a private Win32 window station and a real ConPTY"]
fn private_station_unicode_copy_and_repeated_paste() {
    const CHILD: &str = "LAZTTY_PRIVATE_CLIPBOARD_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host::clipboard_test::private_station_unicode_copy_and_repeated_paste",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    verify_pastes(|session| {
        // SAFETY: `private_clipboard` runs on an isolated test thread with its own window station/desktop.
        unsafe { private_clipboard(session) }
    });
}

const SAMPLE: &str = "日本語\r\n二行目\r\n";
const READY: &str = "LAZTTY-PASTE-READY";

#[test]
#[ignore = "launched as the ConPTY child by the paste tests"]
fn unicode_paste_pty_child() {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    // Serial libtest prints the test name without a newline before entering the fixture.
    writeln!(output, "\n{READY}").unwrap();
    output.flush().unwrap();
    for _ in 0..4 {
        let mut line = String::new();
        assert_ne!(
            input.read_line(&mut line).unwrap(),
            0,
            "paste input ended early"
        );
        writeln!(output, "ACK[{}]", line.trim_end_matches(['\r', '\n'])).unwrap();
        output.flush().unwrap();
    }
}

#[test]
fn unicode_payload_pastes_twice_into_conpty() {
    verify_pastes(|session| {
        for _ in 0..2 {
            session.paste(SAMPLE).unwrap();
        }
    });
}

fn verify_pastes(paste: impl FnOnce(&TerminalSession)) {
    let (tx, rx) = mpsc::channel();

    let session = TerminalSession::spawn(
        vec![
            std::env::current_exe()
                .unwrap()
                .into_os_string()
                .into_string()
                .unwrap(),
            "--exact".into(),
            "host::clipboard_test::unicode_paste_pty_child".into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(), // Exercise the libtest prefix regardless of the parent.
        ],
        70,
        15,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    let screen = || {
        let f = session.snapshot();
        f.cells
            .chunks(usize::from(f.cols))
            .map(|row| {
                row.iter()
                    .filter(|c| !c.wide_spacer)
                    .map(|c| c.text.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let deadline = Instant::now() + Duration::from_secs(15);

    loop {
        let frame = screen();
        if frame.lines().any(|line| line.trim_end() == READY) {
            break;
        }
        assert!(
            !session.exited() && Instant::now() < deadline,
            "waiting for {READY} (PTY exited={}): {frame}",
            session.exited()
        );
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }

    paste(&session);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !session.exited() {
        assert!(
            Instant::now() < deadline,
            "waiting for the four paste replies: {}",
            screen()
        );
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }
    let received = screen();
    assert_eq!(received.matches("ACK[日本語]").count(), 2, "{received}");
    assert_eq!(received.matches("ACK[二行目]").count(), 2, "{received}");
}

unsafe fn private_clipboard(session: &TerminalSession) {
    // The station name is unique to this child process. Verify its identity
    // SAFETY: Creates and assigns an isolated test window station/desktop before clipboard APIs run, restoring and closing handles before exit.
    unsafe {
        let name = format!(
            "LazttyClipboardTest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let original = GetProcessWindowStation();
        let original_desktop = GetThreadDesktop(GetCurrentThreadId());
        // Ask the object's default DACL for the rights available to this user.
        const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
        let station = CreateWindowStationW(wide(&name).as_ptr(), 0, MAXIMUM_ALLOWED, null());
        assert!(
            !station.is_null(),
            "CreateWindowStation: {}",
            std::io::Error::last_os_error()
        );
        assert_ne!(SetProcessWindowStation(station), 0);
        let desktop = CreateDesktopW(
            wide("Clipboard").as_ptr(),
            null(),
            null(),
            0,
            MAXIMUM_ALLOWED,
            null(),
        );
        assert!(!desktop.is_null());
        assert_ne!(SetThreadDesktop(desktop), 0);
        let mut actual = [0u16; 256];
        assert_ne!(
            GetUserObjectInformationW(
                GetProcessWindowStation(),
                UOI_NAME,
                actual.as_mut_ptr().cast(),
                512,
                null_mut()
            ),
            0
        );
        let actual =
            String::from_utf16_lossy(&actual[..actual.iter().position(|v| *v == 0).unwrap()]);
        assert_eq!(actual, name);
        let owner = CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!owner.is_null());
        set_clipboard(owner, SAMPLE);
        for _ in 0..2 {
            let copied = get_clipboard(owner).expect("CF_UNICODETEXT");
            assert_eq!(copied, SAMPLE);
            session.paste(&copied).unwrap();
        }
        DestroyWindow(owner);
        assert_ne!(SetProcessWindowStation(original), 0);
        assert_ne!(SetThreadDesktop(original_desktop), 0);
        CloseDesktop(desktop);
        CloseWindowStation(station);
    }
}
