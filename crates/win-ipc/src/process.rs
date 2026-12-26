//! Owned process handles for local IPC. Pin a PID once and keep all subsequent
//! queries and waits on that same kernel object.
pub mod job;
use crate::security::{ProcessToken, checked};
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
};
use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        QueryFullProcessImageNameW, WaitForSingleObject,
    },
};

fn open_process(access: u32, pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: OpenProcess takes value arguments; the new handle is non-inheritable.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned a non-null, uniquely owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// A pipe peer needs limited queries only, not permission to wait.
pub struct ProcessQuery(OwnedHandle);

impl ProcessQuery {
    pub fn open(pid: u32) -> io::Result<Self> {
        open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid).map(Self)
    }

    pub fn token(&self) -> io::Result<ProcessToken> {
        ProcessToken::open(&self.0)
    }

    pub fn image_path(&self) -> io::Result<OsString> {
        image_path(&self.0)
    }
}

/// Check an existing process handle without reopening its PID.
pub fn image_path(process: &OwnedHandle) -> io::Result<OsString> {
    // Win32 extended-length paths have a maximum of 32,767 UTF-16 code units.
    let mut path = vec![0; 32_768];
    let mut length = path.len() as u32;
    // SAFETY: The process is open for queries; path has length writable UTF-16 elements.
    checked(unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    })?;
    Ok(OsString::from_wide(&path[..length as usize]))
}

/// A workspace or resume owner must support both queries and a zero-time wait.
pub struct ObservedProcess {
    query: ProcessQuery,
}

impl ObservedProcess {
    pub fn open(pid: u32) -> io::Result<Self> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        Ok(Self {
            query: ProcessQuery(open_process(access, pid)?),
        })
    }

    pub fn query(&self) -> &ProcessQuery {
        &self.query
    }

    /// Creation time in FILETIME ticks, as persisted by the workspace owner.
    pub fn creation_time(&self) -> io::Result<u64> {
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: The process is open for queries and the four output buffers are distinct.
        checked(unsafe {
            GetProcessTimes(
                self.query.0.as_raw_handle(),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        })?;
        Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    pub fn poll(&self) -> ProcessState {
        poll(&self.query.0)
    }
}

/// Keep OpenProcess errors distinct from unsuccessful waits. Only an open
/// error may indicate a PID no longer exists.
pub fn poll_exit(pid: u32) -> io::Result<ProcessState> {
    let handle = open_process(PROCESS_SYNCHRONIZE, pid)?;
    Ok(poll(&handle))
}

#[derive(Debug)]
pub enum ProcessState {
    Running,
    Exited,
    Failed(io::Error),
    Unexpected(u32),
}

fn poll(handle: &OwnedHandle) -> ProcessState {
    // SAFETY: Both callers hold a process handle with SYNCHRONIZE for this wait.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => ProcessState::Exited,
        WAIT_TIMEOUT => ProcessState::Running,
        WAIT_FAILED => ProcessState::Failed(io::Error::last_os_error()),
        status => ProcessState::Unexpected(status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{current_user_sid, win_error};
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

    #[test]
    fn peer_and_owner_query_the_same_process_without_consuming_its_handle() -> io::Result<()> {
        let pid = std::process::id();
        let peer = ProcessQuery::open(pid)?;
        let owner = ObservedProcess::open(pid)?;
        let token = peer.token()?;
        let current = ProcessToken::current()?;
        assert_eq!(token.user_sid()?, current_user_sid()?);
        assert_eq!(token.logon_sid()?, current.logon_sid()?);
        assert_eq!(token.integrity_sid()?, current.integrity_sid()?);
        assert_eq!(token.elevated()?, current.elevated()?);
        drop(token);
        assert_eq!(peer.image_path()?, owner.query().image_path()?);
        assert!(owner.creation_time()? > 0);
        assert!(matches!(owner.poll(), ProcessState::Running));
        assert!(matches!(poll_exit(pid)?, ProcessState::Running));
        Ok(())
    }

    #[test]
    fn invalid_pid_retains_the_open_error() {
        assert!(ProcessQuery::open(0).is_err_and(|e| win_error(&e, ERROR_INVALID_PARAMETER)));
        assert!(ObservedProcess::open(0).is_err_and(|e| win_error(&e, ERROR_INVALID_PARAMETER)));
        assert!(poll_exit(0).is_err_and(|e| win_error(&e, ERROR_INVALID_PARAMETER)));
    }
}
