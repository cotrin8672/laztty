//! A Windows Ctrl+C is broadcast to attached processes. An executable shim
//! can exit with STATUS_CONTROL_C_EXIT while the shell it launched handles
//! the interrupt and resumes its prompt.
use std::{
    collections::HashMap,
    mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::{INVALID_HANDLE_VALUE, STATUS_CONTROL_C_EXIT, WAIT_OBJECT_0, WAIT_TIMEOUT},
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

struct Descendant {
    process: Option<OwnedHandle>,
    children: Vec<Descendant>,
}

pub(crate) struct InterruptWatch {
    root: u32,
    stop: OwnedHandle,
    family: Mutex<Vec<Descendant>>,
}
impl InterruptWatch {
    pub fn new(root: u32) -> std::io::Result<Self> {
        // SAFETY: Null security attributes and name create an unnamed manual-reset event.
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            root,
            // SAFETY: `handle` is non-null and freshly created by `CreateEventW` above.
            stop: unsafe { OwnedHandle::from_raw_handle(handle) },
            family: Mutex::default(),
        })
    }
    pub fn stop(&self) {
        // SAFETY: `self.stop` is a live owned event handle.
        unsafe {
            SetEvent(self.stop.as_raw_handle());
        }
    }

    fn visit_processes(mut visit: impl FnMut(&PROCESSENTRY32W)) -> bool {
        // SAFETY: `TH32CS_SNAPPROCESS` with pid 0 takes a system-wide process snapshot.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `snapshot` was verified not to be `INVALID_HANDLE_VALUE`.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = PROCESSENTRY32W {
            dwSize: mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `snapshot` is a valid toolhelp snapshot and `entry.dwSize` is initialized.
        let mut ok = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
        while ok != 0 {
            visit(&entry);
            // SAFETY: `snapshot` is valid and `entry` remains initialized across iterations.
            ok = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
        }
        true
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
        });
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
        if !Self::visit_processes(|entry| {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
        }) {
            return;
        }
        fn collect(parent: u32, children: &mut HashMap<u32, Vec<u32>>) -> Vec<Descendant> {
            children
                .remove(&parent)
                .unwrap_or_default()
                .into_iter()
                .map(|pid| {
                    // SAFETY: Opening a process by PID with valid access flags is safe; null return is checked.
                    let h = unsafe {
                        OpenProcess(
                            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                            0,
                            pid,
                        )
                    };
                    Descendant {
                        process: (!h.is_null()).then(|| {
                            // SAFETY: `h` is non-null and uniquely owned from `OpenProcess`.
                            unsafe { OwnedHandle::from_raw_handle(h) }
                        }),
                        children: collect(pid, children),
                    }
                })
                .collect()
        }
        *self.family.lock().unwrap() = collect(self.root, &mut children);
    }

    pub fn wait_after_exit(&self, status: u32) {
        if status != STATUS_CONTROL_C_EXIT as u32 {
            return;
        }
        let family = mem::take(&mut *self.family.lock().unwrap());
        for child in family {
            if !self.wait_branch(child) {
                break;
            }
        }
    }

    fn wait_branch(&self, child: Descendant) -> bool {
        if let Some(process) = child.process {
            let handle = process.as_raw_handle();
            // SAFETY: `handle` is borrowed from the live `OwnedHandle` `process`.
            if unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT {
                let handles = [self.stop.as_raw_handle(), handle];
                // SAFETY: `handles` holds 2 valid live handles (`self.stop` and `process`).
                if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) }
                    != WAIT_OBJECT_0 + 1
                {
                    return false;
                }
                let mut code = 0;
                // SAFETY: `handle` is a valid process handle opened with `PROCESS_QUERY_LIMITED_INFORMATION`.
                if unsafe { GetExitCodeProcess(handle, &mut code) } == 0
                    || code != STATUS_CONTROL_C_EXIT as u32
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
