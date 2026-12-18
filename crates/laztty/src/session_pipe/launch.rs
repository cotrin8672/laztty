use super::{SERVER_SSH_SHARE_FLAG, SERVER_SUBCOMMAND, Scope, VerifiedImage, checked, win_error};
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
    let flags =
        CREATE_SUSPENDED | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    let (breakaway, silent_fallback) = job_launch_options()?;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let create = |breakaway| {
        let mut command = command.clone();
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
    if let Err(error) = generation
        .check_child(&process)
        .and_then(|()| resume_independent(&process, &thread))
    {
        // This is our still-suspended process. It must not survive a failed
        // SAFETY: `process` is a live owned handle to our still-suspended child process.
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        return Err(error);
    }
    Ok((process, generation))
}

fn resume_independent(process: &OwnedHandle, thread: &OwnedHandle) -> Result<()> {
    ensure!(
        !in_job(process.as_raw_handle())?,
        "this Windows job hierarchy did not allow an independent session server"
    );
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
        .context("check the session server's Windows job membership")?;
    Ok(result != 0)
}

fn job_launch_options() -> Result<(u32, bool)> {
    // SAFETY: `GetCurrentProcess` returns the always-valid current-process pseudo-handle.
    if !in_job(unsafe { GetCurrentProcess() })? {
        return Ok((0, false));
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
    let flags = limits.BasicLimitInformation.LimitFlags;
    let silent = flags & JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK != 0;
    ensure!(
        silent || flags & JOB_OBJECT_LIMIT_BREAKAWAY_OK != 0,
        "this Windows job does not allow an independent session server"
    );
    // Even when the innermost job permits silent breakaway, an enclosing
    // job can require the explicit flag. The child is inspected either way.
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
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn server_command_preserves_the_quoted_image_and_exact_role_words() {
        let image = OsStr::new(r"C:\テスト folder\laztty-server.exe");
        for (scope, expected) in [
            (
                Scope::Logon,
                "\"C:\\テスト folder\\laztty-server.exe\" __session-server\0",
            ),
            (
                Scope::SshShare,
                "\"C:\\テスト folder\\laztty-server.exe\" __session-server --ssh-share\0",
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
