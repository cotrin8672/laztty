use super::{
    SERVER_DETACHED_FLAG, SERVER_SSH_SHARE_FLAG, SERVER_SUBCOMMAND, Scope, VerifiedImage, checked,
    win_error,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, OsString},
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, HANDLE, STILL_ACTIVE},
    System::{
        JobObjects::{
            IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            QueryInformationJobObject,
        },
        Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED,
            CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, GetCurrentProcess,
            GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, TerminateProcess,
        },
    },
};

// Preserve the Windows environment order and drive entries (=C:=...).
fn server_environment(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<u16> {
    let mut block = Vec::new();
    for (key, value) in vars {
        if key.eq_ignore_ascii_case(laztty_terminal_api::RESUME_TOKEN_ENV) {
            continue;
        }
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn server_command(exe: &OsStr, scope: Scope) -> Vec<u16> {
    let mut command: Vec<_> = [b'"' as u16]
        .into_iter()
        .chain(exe.encode_wide())
        .chain("\" ".encode_utf16())
        .chain(SERVER_SUBCOMMAND.encode_utf16())
        .collect();
    command.push(b' ' as u16);
    command.extend(SERVER_DETACHED_FLAG.encode_utf16());
    if scope == Scope::SshShare {
        command.push(b' ' as u16);
        command.extend(SERVER_SSH_SHARE_FLAG.encode_utf16());
    }
    command.push(0);
    command
}

pub(super) fn start(
    scope: Scope,
    image: Option<&VerifiedImage>,
) -> Result<(OwnedHandle, super::generations::Launch)> {
    let generation = super::generations::server_binary(scope, image)?;
    let exe = &generation.exe;
    let cwd = exe
        .parent()
        .context("resolve the session server's executable directory")?;
    let application: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let directory: Vec<_> = cwd.as_os_str().encode_wide().chain([0]).collect();
    let command = server_command(exe.as_os_str(), scope);
    let environment = server_environment(std::env::vars_os());
    let process = spawn_detached(&application, &command, &environment, &directory, |child| {
        generation.check_child(child)
    })?;
    Ok((process, generation))
}

fn spawn_detached(
    application: &[u16],
    command: &[u16],
    environment: &[u16],
    directory: &[u16],
    check_child: impl FnOnce(&OwnedHandle) -> Result<()>,
) -> Result<OwnedHandle> {
    let flags =
        CREATE_SUSPENDED | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    let (breakaway, silent_fallback) = job_launch_options()?;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let create = |breakaway| {
        let mut command = command.to_vec();
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: UTF-16 buffers, `STARTUPINFOW`, and `PROCESS_INFORMATION` out-pointer remain valid through `CreateProcessW`.
        checked(unsafe {
            CreateProcessW(
                application.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                flags | breakaway,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                &startup,
                &mut child,
            )
        })?;
        Ok(child)
    };
    let child = match create(breakaway) {
        Err(error) if silent_fallback && win_error(&error, ERROR_ACCESS_DENIED) => create(0),
        result => result,
    }
    .context("start the independent local session server")?;
    // SAFETY: `CreateProcessW` succeeded and initialized `child.hProcess` as an owned handle.
    let process = unsafe { OwnedHandle::from_raw_handle(child.hProcess) };
    // SAFETY: `CreateProcessW` succeeded and initialized `child.hThread` as an owned handle.
    let thread = unsafe { OwnedHandle::from_raw_handle(child.hThread) };
    if let Err(error) = check_child(&process).and_then(|()| resume_independent(&thread)) {
        // This is our still-suspended process. It must not survive a failed check or resume.
        // SAFETY: `process` is a live owned handle to our still-suspended child process.
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        return Err(error);
    }
    Ok(process)
}

fn resume_independent(thread: &OwnedHandle) -> Result<()> {
    // Windows breakaway stops at any outer job that disallows further
    // breakaway, leaving `IsProcessInJob(child, NULL)` true even after the
    // child escapes the launcher's inner job (see openai/codex#44503).
    // SAFETY: `thread` is the live primary thread handle returned by `CreateProcessW`.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error())
            .context("resume the independent local session server");
    }
    Ok(())
}

fn in_job(process: HANDLE) -> Result<bool> {
    let mut result = 0;
    // SAFETY: `process` is a valid process handle and `result` is a valid out-pointer.
    checked(unsafe { IsProcessInJob(process, ptr::null_mut(), &mut result) })
        .context("check whether this process is in a Windows job")?;
    Ok(result != 0)
}

fn immediate_job_flags() -> Result<Option<u32>> {
    // SAFETY: `GetCurrentProcess` returns the always-valid current-process pseudo-handle.
    if !in_job(unsafe { GetCurrentProcess() })? {
        return Ok(None);
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: `limits` is sized to `size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()` for the current job query.
    checked(unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ptr::null_mut(),
        )
    })
    .context("check whether the Windows job permits an independent session server")?;
    Ok(Some(limits.BasicLimitInformation.LimitFlags))
}

// A null job handle always queries the calling process's *immediate* job.
// Only the server itself can do this check after Windows applies breakaway.
#[cfg(any(feature = "server", test))]
pub(crate) fn check_detached_job() -> Result<()> {
    use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if let Some(flags) = immediate_job_flags()? {
        ensure!(
            flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE == 0,
            "remaining job has KILL_ON_JOB_CLOSE"
        );
        tracing::warn!(
            "session server remains in a Windows job; limits on enclosing jobs are unknown"
        );
    }
    Ok(())
}

fn job_launch_options() -> Result<(u32, bool)> {
    let Some(flags) = immediate_job_flags()? else {
        return Ok((0, false));
    };
    let silent = flags & JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK != 0;
    ensure!(
        silent || flags & JOB_OBJECT_LIMIT_BREAKAWAY_OK != 0,
        "this Windows job does not allow an independent session server"
    );
    // Even a silent-breakaway job can have a parent that requires the explicit
    // flag. The child checks its remaining immediate job before listening.
    Ok((CREATE_BREAKAWAY_FROM_JOB, silent))
}

pub(super) fn exit_code(process: &OwnedHandle) -> Option<u32> {
    let mut code = 0;
    // SAFETY: `process` is a live owned process handle and `code` is a valid out-pointer.
    let success = unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) };
    (success != 0 && code != STILL_ACTIVE as u32).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::windows::{ffi::OsStringExt, io::IntoRawHandle},
        path::Path,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                SetInformationJobObject,
            },
            Threading::WaitForSingleObject,
        },
    };

    const JOB_HELPER_MODE_ENV: &str = "LAZTTY_TEST_JOB_LAUNCH_MODE";
    const JOB_HELPER_DIR_ENV: &str = "LAZTTY_TEST_JOB_LAUNCH_DIR";
    const CHILD_READY_ENV: &str = "LAZTTY_TEST_DETACHED_READY";
    const CHILD_RELEASE_ENV: &str = "LAZTTY_TEST_DETACHED_RELEASE";
    const CHILD_DONE_ENV: &str = "LAZTTY_TEST_DETACHED_DONE";

    struct KillOnDrop(OwnedHandle);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an owned process handle opened with `PROCESS_TERMINATE`.
            unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        }
    }

    fn create_job(limit_flags: u32) -> OwnedHandle {
        // SAFETY: Creating an anonymous Windows Job Object with null attributes and name is valid.
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        assert!(
            !handle.is_null(),
            "CreateJobObjectW failed: {}",
            io::Error::last_os_error()
        );
        // SAFETY: `CreateJobObjectW` returned a newly created owned handle.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        if limit_flags != 0 {
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = limit_flags;
            // SAFETY: `job` is a valid job handle and `limits` matches `JobObjectExtendedLimitInformation`.
            checked(unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            })
            .expect("SetInformationJobObject");
        }
        job
    }

    fn assign_current_to_job(job: &OwnedHandle) {
        // SAFETY: `job` is a valid job handle and `GetCurrentProcess` returns the current process pseudo-handle.
        checked(unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) })
            .expect("AssignProcessToJobObject");
    }

    fn in_specific_job(process: &OwnedHandle, job: HANDLE) -> bool {
        let mut result = 0;
        // SAFETY: Both `process` and `job` are valid handles and `result` is a valid out-pointer.
        checked(unsafe { IsProcessInJob(process.as_raw_handle(), job, &mut result) })
            .expect("IsProcessInJob");
        result != 0
    }

    fn wait_for_file(path: &Path, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        path.exists()
    }

    fn probe_launch_args(dir: &Path) -> (Vec<u16>, Vec<u16>, Vec<u16>, Vec<u16>) {
        let exe = std::env::current_exe().expect("current test executable");
        let cwd = exe.parent().expect("test executable directory");
        let application: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
        let directory: Vec<_> = cwd.as_os_str().encode_wide().chain([0]).collect();
        let command: Vec<_> = [b'"' as u16]
            .into_iter()
            .chain(exe.as_os_str().encode_wide())
            .chain(
                "\" --exact session_pipe::launch::tests::detached_child_probe --nocapture\0"
                    .encode_utf16(),
            )
            .collect();
        let vars = std::env::vars_os()
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case(JOB_HELPER_MODE_ENV)
                    && !k.eq_ignore_ascii_case(JOB_HELPER_DIR_ENV)
            })
            .chain([
                (
                    OsString::from(CHILD_READY_ENV),
                    dir.join("ready").into_os_string(),
                ),
                (
                    OsString::from(CHILD_RELEASE_ENV),
                    dir.join("release").into_os_string(),
                ),
                (
                    OsString::from(CHILD_DONE_ENV),
                    dir.join("done").into_os_string(),
                ),
            ]);
        let environment = server_environment(vars);
        (application, command, environment, directory)
    }

    fn run_job_helper(mode: &str, dir: &Path) {
        let exe = std::env::current_exe().expect("current test executable");
        let output = Command::new(&exe)
            .args([
                "--exact",
                "session_pipe::launch::tests::job_launch_helper",
                "--nocapture",
            ])
            .env(JOB_HELPER_MODE_ENV, mode)
            .env(JOB_HELPER_DIR_ENV, dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn job launch helper");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "helper ({mode}) failed:\nstdout:\n{stdout}\nstderr:\n{stderr}",
        );
    }

    #[test]
    fn detached_child_probe() {
        let Some(ready) = std::env::var_os(CHILD_READY_ENV) else {
            return;
        };
        let release = std::env::var_os(CHILD_RELEASE_ENV).expect("release path");
        let done = std::env::var_os(CHILD_DONE_ENV).expect("done path");
        if let Err(error) = check_detached_job() {
            std::fs::write(
                Path::new(&ready).with_file_name("rejected"),
                error.to_string(),
            )
            .expect("record failed lifetime check");
            return;
        }
        std::fs::write(&ready, "ready").expect("write ready marker");
        assert!(
            wait_for_file(Path::new(&release), Duration::from_secs(10)),
            "timed out waiting for release marker"
        );
        std::fs::write(&done, "done").expect("write done marker");
    }

    #[test]
    fn job_launch_helper() {
        let Some(mode) = std::env::var(JOB_HELPER_MODE_ENV).ok() else {
            return;
        };
        let dir =
            std::path::PathBuf::from(std::env::var_os(JOB_HELPER_DIR_ENV).expect("helper dir"));
        let (application, command, environment, directory) = probe_launch_args(&dir);

        match mode.as_str() {
            "restrictive" => {
                let restrictive = create_job(0);
                assign_current_to_job(&restrictive);
                let error =
                    spawn_detached(&application, &command, &environment, &directory, |_| Ok(()))
                        .expect_err("restrictive immediate job must reject detached launch");
                assert!(
                    error
                        .to_string()
                        .contains("this Windows job does not allow an independent session server"),
                    "unexpected error: {error:#}"
                );
            }
            "reject_check" => {
                let outer = create_job(0);
                let inner = create_job(JOB_OBJECT_LIMIT_BREAKAWAY_OK);
                assign_current_to_job(&outer);
                assign_current_to_job(&inner);
                let mut checked_child = None;
                let error =
                    spawn_detached(&application, &command, &environment, &directory, |child| {
                        checked_child = Some(KillOnDrop(child.try_clone()?));
                        assert!(in_specific_job(child, outer.as_raw_handle()));
                        assert!(!in_specific_job(child, inner.as_raw_handle()));
                        anyhow::bail!("rejected by child check")
                    })
                    .expect_err("failed child check must abort launch");
                assert!(
                    error.to_string().contains("rejected by child check"),
                    "unexpected error: {error:#}"
                );
                let child = checked_child.expect("callback observed exact suspended child");
                // SAFETY: A duplicate of the handle returned by CreateProcessW; not a PID lookup.
                let status = unsafe { WaitForSingleObject(child.0.as_raw_handle(), 5_000) };
                assert_eq!(status, WAIT_OBJECT_0);
                assert_eq!(exit_code(&child.0), Some(1));
            }
            "explicit_breakaway" | "silent_breakaway" | "kill_outer" => {
                let breakaway_flag = if mode != "silent_breakaway" {
                    JOB_OBJECT_LIMIT_BREAKAWAY_OK
                } else {
                    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK
                };
                let outer = create_job(if mode == "kill_outer" {
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                } else {
                    0
                });
                let inner = create_job(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | breakaway_flag);
                assign_current_to_job(&outer);
                assign_current_to_job(&inner);
                // Keep both job handles open until the helper process exits so
                // unwinding on assertion failure reports a real test failure
                // instead of terminating with exit code 0 via KILL_ON_JOB_CLOSE.
                let outer_handle = outer.into_raw_handle();
                let inner_handle = inner.into_raw_handle();
                let child =
                    spawn_detached(&application, &command, &environment, &directory, |child| {
                        assert!(
                            in_specific_job(child, outer_handle),
                            "child must retain the outer residual job"
                        );
                        assert!(
                            !in_specific_job(child, inner_handle),
                            "child must break away from the inner job"
                        );
                        assert!(
                            in_job(child.as_raw_handle())?,
                            "child must still report residual job membership"
                        );
                        Ok(())
                    })
                    .expect("residual outer job must allow detached launch");
                if mode == "kill_outer" {
                    // SAFETY: This handle refers to exactly the test child just created.
                    let status = unsafe { WaitForSingleObject(child.as_raw_handle(), 5_000) };
                    assert_eq!(status, WAIT_OBJECT_0);
                    assert_eq!(exit_code(&child), Some(0));
                    assert_eq!(
                        std::fs::read_to_string(dir.join("rejected")).expect("refusal reason"),
                        "remaining job has KILL_ON_JOB_CLOSE"
                    );
                    assert!(
                        !dir.join("ready").exists(),
                        "server must refuse before becoming ready"
                    );
                } else {
                    assert!(
                        wait_for_file(&dir.join("ready"), Duration::from_secs(5)),
                        "detached child never reached ready state"
                    );
                }
            }
            other => panic!("unknown helper mode: {other}"),
        }
    }

    #[test]
    fn nested_residual_job_allows_breakaway_and_survives_inner_job_close() {
        for mode in ["explicit_breakaway", "silent_breakaway"] {
            let temp = tempfile::tempdir().expect("temp dir");
            run_job_helper(mode, temp.path());

            // The helper has exited, closing the inner job. Only this test's child
            // can read its private release marker and acknowledge it.
            std::fs::write(temp.path().join("release"), "go").expect("write release marker");
            assert!(
                wait_for_file(&temp.path().join("done"), Duration::from_secs(5)),
                "detached child ({mode}) did not survive inner job closure"
            );
        }
    }

    #[test]
    fn detached_server_refuses_kill_on_close_residual_job() {
        let temp = tempfile::tempdir().expect("temp dir");
        run_job_helper("kill_outer", temp.path());
    }

    #[test]
    fn restrictive_immediate_job_refuses_detached_launch() {
        let temp = tempfile::tempdir().expect("temp dir");
        run_job_helper("restrictive", temp.path());
    }

    #[test]
    fn failed_child_check_terminates_suspended_server() {
        let temp = tempfile::tempdir().expect("temp dir");
        run_job_helper("reject_check", temp.path());
        assert!(!temp.path().join("ready").exists());
    }

    #[test]
    fn server_command_preserves_the_quoted_image_and_exact_role_words() {
        let image = OsStr::new(r"C:\テスト folder\laztty-server.exe");
        for (scope, expected) in [
            (
                Scope::Logon,
                "\"C:\\テスト folder\\laztty-server.exe\" __session-server --detached\0",
            ),
            (
                Scope::SshShare,
                "\"C:\\テスト folder\\laztty-server.exe\" __session-server --detached --ssh-share\0",
            ),
        ] {
            assert!(
                server_command(image, scope)
                    .into_iter()
                    .eq(expected.encode_utf16())
            );
        }
    }

    #[test]
    fn server_environment_preserves_windows_entries_and_double_terminates() {
        let vars = [
            ("=C:".into(), r"C:\work".into()),
            ("EMPTY".into(), "".into()),
            ("Osc7577_token".into(), "private".into()),
            ("OSC7577_TOKEN_EXTRA".into(), "東京=a".into()),
            ("RAW".into(), OsString::from_wide(&[0xd800])),
        ];
        let expected: Vec<_> = "=C:=C:\\work\0EMPTY=\0OSC7577_TOKEN_EXTRA=東京=a\0RAW="
            .encode_utf16()
            .chain([0xd800, 0, 0])
            .collect();
        assert_eq!(server_environment(vars.into_iter()), expected);
        assert_eq!(
            server_environment([("OSC7577_TOKEN".into(), "private".into())].into_iter()),
            [0, 0]
        );
    }
}
