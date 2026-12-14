use super::*;

fn command(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

#[test]
fn hooks_preserve_interactive_options_and_never_include_job_arguments() {
    const ID: &str = "4e925ea7fd154cab8a83ff0a476f7682";
    for (pwsh, id, flags) in [
        (
            command(&[
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                "-NoLogo",
                "-NoProfile",
            ]),
            ID,
            ["-NoExit", "-Command"].as_slice(),
        ),
        (
            command(&["PWSH", "-NoExit"]),
            "00001111222233334444555566667777",
            &["-Command"],
        ),
    ] {
        let launched = hook(&pwsh, id).unwrap();
        let (source, options) = launched.split_last().unwrap();
        assert_eq!(&options[..pwsh.len()], &pwsh);
        assert_eq!(&options[pwsh.len()..], flags);
        // Wait on the child itself. A native pipeline can exit early on Ctrl+C.
        let args = source
            .strip_prefix("[System.Diagnostics.Process]::Start($env:LAZTTY_EXE, '")
            .and_then(|s| s.strip_suffix("').WaitForExit()"))
            .expect("expected a direct process wait");
        assert_eq!(args, format!("__resume-job {id}"));
    }

    let nu = command(&["nu.exe", "--no-history", "--login"]);
    let launched = hook(&nu, ID).unwrap();
    assert_eq!(&launched[..nu.len()], &nu);
    assert_eq!(
        &launched[nu.len()..],
        [
            "--execute",
            "^$env.LAZTTY_EXE __resume-job '4e925ea7fd154cab8a83ff0a476f7682'"
        ]
    );
}

#[test]
fn unknown_shells_and_explicit_scripts_keep_direct_launch() {
    for args in [
        &[][..],
        &["cmd.exe", "/q"],
        &["pwsh", "-Command", "Get-Date"],
        &["pwsh", "-File", "profile.ps1"],
        &["nu", "script.nu"],
        &["nu", "--execute", "version"],
        &["nu.cmd"],
    ] {
        assert!(hook(&command(args), "id").is_none());
    }
}

#[test]
fn an_existing_session_client_cannot_claim_its_own_shell_hook() {
    let pid = std::process::id();
    assert!(resume::job_peer(None, pid).is_some());
    assert!(resume::job_peer(Some(pid), pid).is_none());
}

#[test]
fn cancellation_while_waiting_retires_the_hook() {
    let id = "cancelled-while-waiting";
    let pending = PendingHook::register(id.into());
    let active = std::cell::Cell::new(true);
    let error = pending
        .wait(
            || active.replace(false),
            || false,
            Instant::now() + Duration::from_secs(2),
        )
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "shell preparation cancelled");
    assert!(!lock_or_recover(&PENDING).contains_key(id));
}

#[test]
fn early_shell_exit_and_timeout_retire_only_the_failed_hook() {
    let other = PendingHook::register("other-shell".into());
    for (id, exited, remaining, reason) in [
        (
            "exited",
            true,
            Duration::from_secs(2),
            "shell exited before the hook was ready",
        ),
        (
            "timed-out",
            false,
            Duration::ZERO,
            "shell startup timed out; review the program again",
        ),
    ] {
        let pending = PendingHook::register(id.into());
        assert!(lock_or_recover(&PENDING).contains_key(id));
        let error = pending
            .wait(|| true, || exited, Instant::now() + remaining)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), reason);
        let hooks = lock_or_recover(&PENDING);
        assert!(!hooks.contains_key(id));
        assert!(hooks.contains_key(&other.id));
    }
}

#[test]
fn job_command_line_keeps_the_approved_image_separate_from_the_original_name() {
    let image = Path::new(r"C:\Program Files\editor.exe");
    let args = command(&["editor", "", "with space\\", "日本語", "a\"b"]);
    let (actual_image, command_line) = laztty_core::resume_command_line(image, &args).unwrap();
    assert_eq!(
        String::from_utf16(&actual_image).unwrap(),
        "C:\\Program Files\\editor.exe\0"
    );
    assert_eq!(
        String::from_utf16(&command_line).unwrap(),
        "\"editor\" \"\" \"with space\\\\\" 日本語 \"a\\\"b\"\0"
    );
    assert!(laztty_core::resume_command_line(image, &command(&["bad\"name"])).is_err());
    assert!(laztty_core::resume_command_line(image, &command(&["editor", "bad\0arg"])).is_err());
}
