use laztty_win_ipc::{
    process::{ObservedProcess, ProcessState},
    security::ProcessToken,
};
use std::{collections::HashMap, io, path::PathBuf};

pub(in crate::session_server) fn elevated() -> io::Result<bool> {
    ProcessToken::current()?.elevated()
}

pub(super) struct Inspector {
    root_pid: u32,
    root: Process,
}

pub(super) struct Identity {
    pub(super) ancestry: Vec<u32>,
    pub(super) created: u64,
    handle: ObservedProcess,
}

impl Identity {
    pub(super) fn image(&self) -> Option<PathBuf> {
        let path = PathBuf::from(self.handle.query().image_path().ok()?);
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
        self.root
            .handle
            .query()
            .image_path()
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

fn exited(process: &ObservedProcess) -> bool {
    // Resume requires positive evidence that the process is still running.
    !matches!(process.poll(), ProcessState::Running)
}

struct Process {
    handle: ObservedProcess,
    created: u64,
    sid: String,
}

impl Process {
    fn open(pid: u32) -> io::Result<Self> {
        let handle = ObservedProcess::open(pid)?;
        let created = handle.creation_time()?;
        let sid = handle.query().token()?.user_sid()?;
        Ok(Self {
            handle,
            created,
            sid,
        })
    }
}

#[cfg(test)]
mod tests;
