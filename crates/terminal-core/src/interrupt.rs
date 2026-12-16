//! A Windows Ctrl+C is broadcast to attached processes. An executable shim
//! can exit with STATUS_CONTROL_C_EXIT while the shell it launched handles
//! the interrupt and resumes its prompt.
#![warn(clippy::multiple_unsafe_ops_per_block)]

use std::{
    collections::HashMap,
    mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE, STATUS_CONTROL_C_EXIT, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            CreateEventW, GetExitCodeProcess, INFINITE, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SetEvent,
            WaitForMultipleObjects, WaitForSingleObject,
        },
    },
};

/// Snapshot parent PIDs for tracing a pane's process tree. IDs can be reused,
/// so callers must check creation times before relying on a relationship.
pub fn process_parents() -> std::io::Result<HashMap<u32, u32>> {
    let mut parents = HashMap::new();
    InterruptWatch::visit_processes(|entry| {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
    })?;
    Ok(parents)
}

struct Descendant {
    process: Option<OwnedHandle>,
    children: Vec<Descendant>,
}

pub(crate) struct InterruptWatch {
    pub(crate) root: u32,
    stop: OwnedHandle,
    family: Mutex<Vec<Descendant>>,
}
impl InterruptWatch {
    #[allow(unsafe_code)]
    pub fn new(root: u32) -> std::io::Result<Self> {
        // SAFETY: Null security attributes and name pointers are permitted by `CreateEventW`
        // to create an unnamed manual-reset event.
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            root,
            // SAFETY: `handle` is a valid, non-null event handle freshly created by `CreateEventW`
            // above, transferring unique ownership to `OwnedHandle`.
            stop: unsafe { OwnedHandle::from_raw_handle(handle) },
            family: Mutex::default(),
        })
    }
    #[allow(unsafe_code)]
    pub fn stop(&self) {
        // SAFETY: `self.stop` is a live `OwnedHandle` to an event that remains valid for the
        // duration of `SetEvent`.
        unsafe {
            SetEvent(self.stop.as_raw_handle());
        }
    }

    #[allow(unsafe_code)]
    fn visit_processes(mut visit: impl FnMut(&PROCESSENTRY32W)) -> std::io::Result<()> {
        // SAFETY: `CreateToolhelp32Snapshot` takes only value arguments; `TH32CS_SNAPPROCESS` with
        // pid 0 captures a system-wide snapshot and `INVALID_HANDLE_VALUE` is checked immediately.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `snapshot` was returned by `CreateToolhelp32Snapshot` above and verified not to
        // be `INVALID_HANDLE_VALUE`, transferring unique ownership to `OwnedHandle`.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = PROCESSENTRY32W {
            dwSize: mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `snapshot` is a live toolhelp snapshot handle, `&mut entry` is a valid writable
        // `PROCESSENTRY32W` out-pointer, and `entry.dwSize` is initialized.
        let mut ok = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
        while ok != 0 {
            visit(&entry);
            // SAFETY: `snapshot` remains a live toolhelp snapshot handle and `&mut entry` remains a
            // valid writable `PROCESSENTRY32W` out-pointer with `dwSize` set.
            ok = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
            Ok(())
        } else {
            Err(error)
        }
    }

    pub fn running_program(&self, candidates: &[&str]) -> Option<String> {
        let mut parents = HashMap::new();
        let mut matches = Vec::new();
        Self::visit_processes(|entry| {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            let name = &entry.szExeFile[..entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len())];
            if let Some(candidate) = candidates.iter().find(|p| {
                p.len() == name.len()
                    && p.bytes()
                        .zip(name)
                        .all(|(a, &b)| b < 128 && a.eq_ignore_ascii_case(&(b as u8)))
            }) {
                matches.push((entry.th32ProcessID, *candidate));
            }
        })
        .ok()?;
        matches.into_iter().find_map(|(mut pid, name)| {
            // A snapshot may contain stale parent IDs. Bound traversal even if a PID was reused.
            for _ in 0..parents.len() {
                if pid == self.root {
                    return Some(name.to_owned());
                }
                pid = *parents.get(&pid)?;
                if pid == 0 {
                    break;
                }
            }
            None
        })
    }

    /// Snapshot before delivering ETX, while intermediary shim processes
    /// still exist. Open handles identify this family even if PIDs get reused.
    pub fn prepare(&self) {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        if Self::visit_processes(|entry| {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
        })
        .is_err()
        {
            return;
        }
        #[allow(unsafe_code)]
        fn collect(parent: u32, children: &mut HashMap<u32, Vec<u32>>) -> Vec<Descendant> {
            children
                .remove(&parent)
                .unwrap_or_default()
                .into_iter()
                .map(|pid| {
                    // SAFETY: `OpenProcess` takes only value arguments with valid access flags;
                    // a null handle on failure is checked before wrapping.
                    let h = unsafe {
                        OpenProcess(
                            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                            0,
                            pid,
                        )
                    };
                    Descendant {
                        process: (!h.is_null()).then(|| {
                            // SAFETY: `h` is a valid, non-null process handle uniquely owned from
                            // `OpenProcess` above, transferring ownership to `OwnedHandle`.
                            unsafe { OwnedHandle::from_raw_handle(h) }
                        }),
                        children: collect(pid, children),
                    }
                })
                .collect()
        }
        *crate::worker::lock_or_recover(&self.family) = collect(self.root, &mut children);
    }

    pub fn wait_after_exit(&self, status: u32) {
        if status != STATUS_CONTROL_C_EXIT.cast_unsigned() {
            return;
        }
        let family = mem::take(&mut *crate::worker::lock_or_recover(&self.family));
        for child in family {
            if !self.wait_branch(child) {
                break;
            }
        }
    }

    #[allow(unsafe_code)]
    fn wait_branch(&self, child: Descendant) -> bool {
        if let Some(process) = child.process {
            let handle = process.as_raw_handle();
            // SAFETY: `handle` is borrowed from the live `OwnedHandle` `process`, opened with
            // `PROCESS_SYNCHRONIZE`, and remains valid during `WaitForSingleObject`.
            if unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT {
                let handles = [self.stop.as_raw_handle(), handle];
                // SAFETY: `handles.as_ptr()` points to 2 valid, live synchronizable handles
                // (`self.stop` and `process`) that remain open for the duration of
                // `WaitForMultipleObjects`.
                if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) }
                    != WAIT_OBJECT_0 + 1
                {
                    return false;
                }
                let mut code = 0;
                // SAFETY: `handle` is a live process handle opened with
                // `PROCESS_QUERY_LIMITED_INFORMATION` and `&mut code` is a valid writable `u32`
                // out-pointer.
                if unsafe { GetExitCodeProcess(handle, &mut code) } == 0
                    || code != STATUS_CONTROL_C_EXIT.cast_unsigned()
                {
                    // An interactive shell exited normally. Its background
                    // tasks must not hold the terminal window open.
                    return true;
                }
            }
        }
        child
            .children
            .into_iter()
            .all(|node| self.wait_branch(node))
    }
}
