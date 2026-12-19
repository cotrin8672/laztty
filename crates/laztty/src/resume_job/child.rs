//! The helper is a GUI-subsystem executable. Reattach to its parent console
//! and bypass any pipeline handles which the startup hook used to wait.
#[cfg(test)]
mod tests;

use super::Job;
use anyhow::{Result, ensure};
use laztty_win_ipc::security::checked;
use std::{
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{from_ref, null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0},
    System::{
        Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, CTRL_BREAK_EVENT, CTRL_C_EVENT, GetConsoleCP,
            SetConsoleCtrlHandler,
        },
        Threading::{
            CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
            InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
            UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

fn inheritable(file: &File) -> Result<()> {
    // SAFETY: The handle stays open until the child has inherited it.
    checked(unsafe {
        SetHandleInformation(
            file.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    })?;
    Ok(())
}

// Allocate pointer-aligned storage. Only construct this guard after Windows
// has initialized the list, so every error path deletes it exactly once.
struct Attributes(Vec<usize>);

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: The allocation is still live and has not been resized.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

// The child handles its own Ctrl+C. Keep the helper waiting until it exits
// so that shell and application never compete for terminal input.
unsafe extern "system" fn interrupt(event: u32) -> i32 {
    i32::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
}

pub(super) fn spawn(job: Job) -> Result<OwnedHandle> {
    // SAFETY: No borrowed pointers. The handler is static for this one-shot helper.
    unsafe {
        if GetConsoleCP() == 0 {
            checked(AttachConsole(ATTACH_PARENT_PROCESS))?;
        }
        checked(SetConsoleCtrlHandler(None, 0))?;
        checked(SetConsoleCtrlHandler(Some(interrupt), 1))?;
    }
    let console = |name: &str| OpenOptions::new().read(true).write(true).open(name);
    spawn_with_io(job, console("CONIN$")?, console("CONOUT$")?)
}

fn spawn_with_io(job: Job, input: File, output: File) -> Result<OwnedHandle> {
    let (application, mut command) = laztty_win_ipc::resume_command_line(&job.image, &job.argv)?;
    let mut cwd: Vec<_> = job.cwd.as_os_str().encode_wide().collect();
    ensure!(
        job.cwd.is_absolute() && !cwd.contains(&0),
        "invalid job directory"
    );
    cwd.push(0);
    inheritable(&input)?;
    inheritable(&output)?;
    let handles = [input.as_raw_handle(), output.as_raw_handle()];
    let mut bytes = 0;
    // SAFETY: The null-list sizing call fails by design and writes the size.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
    ensure!(bytes != 0, "missing process attribute list size");
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    // SAFETY: The buffer holds at least the requested number of aligned bytes.
    checked(unsafe {
        InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
    })?;
    let mut attributes = Attributes(storage);
    let list = attributes.0.as_mut_ptr().cast();
    // SAFETY: The list has one slot. Both files and the array backing its
    // value outlive the attribute guard, including on CreateProcessW failure.
    checked(unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(&handles),
            null_mut(),
            null(),
        )
    })?;
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: handles[0],
            hStdOutput: handles[1],
            hStdError: handles[1],
            ..Default::default()
        },
        lpAttributeList: list,
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: Strings are terminated, the command line is writable, startup
    // is the extended structure, and child is a valid out pointer. Windows
    // requires bInheritHandles=TRUE even with an explicit handle list.
    checked(unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT,
            null(),
            cwd.as_ptr(),
            from_ref(&startup).cast(),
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
