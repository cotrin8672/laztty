use super::{get_clipboard, set_clipboard, wide};
use super::{read_unicode, unicode_memory};
use laztty_core::TerminalSession;
use std::{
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
    verify_pastes(|session| unsafe { private_clipboard(session) });
}

const SAMPLE: &str = "日本語\r\n二行目\r\n";

#[test]
fn unicode_payload_pastes_twice_into_conpty() {
    verify_pastes(|session| {
        let handle = unicode_memory(SAMPLE).unwrap();
        for _ in 0..2 {
            let text = read_unicode(handle).unwrap();
            assert_eq!(text, SAMPLE);
            session.paste(&text).unwrap();
        }
        unsafe {
            windows_sys::Win32::Foundation::GlobalFree(handle);
        }
    });
}

fn verify_pastes(paste: impl FnOnce(&TerminalSession)) {
    let (tx, rx) = mpsc::channel();
    let script = "[Console]::WriteLine('READY'); 1..4 | ForEach-Object { $s=[Console]::ReadLine(); [Console]::WriteLine('ACK['+$s+']') }";
    let session = TerminalSession::spawn(
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-Command".into(),
            script.into(),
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
    while !screen().contains("READY") {
        assert!(Instant::now() < deadline);
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }

    paste(&session);
    while !session.exited() {
        assert!(Instant::now() < deadline, "{}", screen());
        let _ = rx.recv_timeout(Duration::from_millis(100));
    }
    let received = screen();
    assert_eq!(received.matches("ACK[日本語]").count(), 2, "{received}");
    assert_eq!(received.matches("ACK[二行目]").count(), 2, "{received}");
}

unsafe fn private_clipboard(session: &TerminalSession) {
    // The station name is unique to this child process. Verify its identity
    // before any clipboard API is called. No interactive desktop is selected.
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
