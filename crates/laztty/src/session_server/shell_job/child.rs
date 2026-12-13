//! The helper is a GUI-subsystem executable. Reattach to its parent console
//! and bypass any pipeline handles which the startup hook used to wait.
use super::Job;
use anyhow::{Result, ensure};
use laztty_win_ipc::security::checked;
use std::{
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0},
    System::{
        Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, CTRL_BREAK_EVENT, CTRL_C_EVENT, GetConsoleCP,
            SetConsoleCtrlHandler,
        },
        Threading::{
            CreateProcessW, INFINITE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
            WaitForSingleObject,
        },
    },
};

fn console(name: &str) -> Result<File> {
    let file = OpenOptions::new().read(true).write(true).open(name)?;
    // SAFETY: The handle stays open until the child has inherited it.
    checked(unsafe {
        SetHandleInformation(
            file.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    })?;
    Ok(file)
}

// The child handles its own Ctrl+C. Keep the helper waiting until it exits
// so that shell and application never compete for terminal input.
unsafe extern "system" fn interrupt(event: u32) -> i32 {
    i32::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
}

pub(super) fn spawn(job: Job) -> Result<OwnedHandle> {
    let (application, mut command) = laztty_core::resume_command_line(&job.image, &job.argv)?;
    let mut cwd: Vec<_> = job.cwd.as_os_str().encode_wide().collect();
    ensure!(
        job.cwd.is_absolute() && !cwd.contains(&0),
        "invalid job directory"
    );
    cwd.push(0);
    // SAFETY: No borrowed pointers. The handler is static for this one-shot helper.
    unsafe {
        if GetConsoleCP() == 0 {
            checked(AttachConsole(ATTACH_PARENT_PROCESS))?;
        }
        checked(SetConsoleCtrlHandler(None, 0))?;
        checked(SetConsoleCtrlHandler(Some(interrupt), 1))?;
    }
    let input = console("CONIN$")?;
    let output = console("CONOUT$")?;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: input.as_raw_handle(),
        hStdOutput: output.as_raw_handle(),
        hStdError: output.as_raw_handle(),
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: Strings are terminated, the command line is writable, startup
    // handles are inheritable and owned here, and child is a valid out pointer.
    checked(unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            0,
            null(),
            cwd.as_ptr(),
            &startup,
            &mut child,
        )
    })?;
    // SAFETY: The successful call transferred both distinct handles to us.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(child.hProcess),
            OwnedHandle::from_raw_handle(child.hThread),
        )
    };
    Ok(process)
}

pub(super) fn wait(child: OwnedHandle) -> Result<()> {
    // SAFETY: This process handle remains owned throughout the wait.
    let status = unsafe { WaitForSingleObject(child.as_raw_handle(), INFINITE) };
    ensure!(status == WAIT_OBJECT_0, "job wait failed");
    Ok(())
}
