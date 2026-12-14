use laztty_win_ipc::security::{SidString, checked, process_token, token_information};
use std::{
    collections::HashMap,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_TIMEOUT},
    Security::{TOKEN_ELEVATION, TOKEN_USER, TokenElevation, TokenUser},
    System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    },
};

pub(in crate::session_server) fn elevated() -> io::Result<bool> {
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle for this process.
    let token = unsafe { process_token(GetCurrentProcess()) }?;
    let info = token_information(&token, TokenElevation).map_err(io::Error::other)?;
    // SAFETY: GetTokenInformation populated this usize-aligned buffer with TOKEN_ELEVATION.
    Ok(unsafe { (*info.as_ptr().cast::<TOKEN_ELEVATION>()).TokenIsElevated != 0 })
}

pub(super) struct Inspector {
    root_pid: u32,
    root: Process,
}

pub(super) struct Identity {
    pub(super) ancestry: Vec<u32>,
    pub(super) created: u64,
    handle: OwnedHandle,
}

impl Identity {
    pub(super) fn image(&self) -> Option<PathBuf> {
        let path = PathBuf::from(crate::session_pipe::image_path(&self.handle).ok()?);
        (path.is_absolute() && path.to_str().is_some()).then_some(path)
    }

    pub(super) fn exited(&self) -> bool {
        exited(&self.handle)
    }
}

impl Inspector {
    pub(super) fn new(root_pid: u32) -> io::Result<Self> {
        Ok(Self {
            root_pid,
            root: Process::open(root_pid)?,
        })
    }

    pub(super) fn is_shell(&self, configured: &super::super::session::ShellImage) -> bool {
        crate::session_pipe::image_path(&self.root.handle)
            .is_ok_and(|actual| configured.matches(std::path::Path::new(&actual)))
    }

    pub(super) fn inspect(&self, pid: u32) -> io::Result<Identity> {
        // Pin the reported process before taking the snapshot. The original
        // pane root is already pinned for the lifetime of the inspector.
        let owner = Process::open(pid)?;
        let ancestry = if pid == self.root_pid {
            if owner.created != self.root.created {
                return Err(invalid_owner());
            }
            vec![pid]
        } else {
            self.ancestry(
                pid,
                owner.created,
                laztty_core::process_parents()?,
                Process::open,
            )?
        };
        if owner.sid != self.root.sid || exited(&self.root.handle) || exited(&owner.handle) {
            return Err(invalid_owner());
        }
        Ok(Identity {
            ancestry,
            created: owner.created,
            handle: owner.handle,
        })
    }

    fn ancestry(
        &self,
        mut pid: u32,
        mut child_created: u64,
        mut parents: HashMap<u32, u32>,
        open: impl Fn(u32) -> io::Result<Process>,
    ) -> io::Result<Vec<u32>> {
        // Reject unrelated or cyclic chains before opening any intermediaries.
        let mut ancestry = vec![pid];
        while pid != self.root_pid {
            pid = parents.remove(&pid).ok_or_else(invalid_owner)?;
            ancestry.push(pid);
        }
        let [_, intermediates @ .., _] = ancestry.as_slice() else {
            return Err(invalid_owner());
        };
        for &pid in intermediates {
            let parent = open(pid)?;
            if parent.sid != self.root.sid || parent.created > child_created {
                return Err(invalid_owner());
            }
            child_created = parent.created;
        }
        if self.root.created > child_created {
            return Err(invalid_owner());
        }
        ancestry.reverse();
        Ok(ancestry)
    }
}

fn invalid_owner() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "unverified resume owner")
}

fn exited(process: &OwnedHandle) -> bool {
    // SAFETY: The handle has SYNCHRONIZE access and remains live during the wait.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) != WAIT_TIMEOUT }
}

struct Process {
    handle: OwnedHandle,
    created: u64,
    sid: String,
}

impl Process {
    fn open(pid: u32) -> io::Result<Self> {
        let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        // SAFETY: Value arguments only. OpenProcess returns null on failure.
        let raw = unsafe { OpenProcess(rights, 0, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The successful call returned a uniquely owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: The process is open for queries and the four outputs are distinct and writable.
        checked(unsafe { GetProcessTimes(raw, &mut created, &mut exit, &mut kernel, &mut user) })?;
        // SAFETY: The process handle remains live throughout the token query.
        let token = unsafe { process_token(raw) }?;
        let info = token_information(&token, TokenUser).map_err(io::Error::other)?;
        // SAFETY: The usize-aligned TokenUser buffer contains TOKEN_USER and
        // its SID storage, which remains live until SidString copies the SID.
        let sid = unsafe { SidString::new((*info.as_ptr().cast::<TOKEN_USER>()).User.Sid) }?;
        Ok(Self {
            handle,
            created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
            sid: sid.to_utf8().map_err(io::Error::other)?,
        })
    }
}

#[cfg(test)]
mod tests;
