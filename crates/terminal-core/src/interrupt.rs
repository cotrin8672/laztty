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
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            root,
            stop: unsafe { OwnedHandle::from_raw_handle(handle) },
            family: Mutex::default(),
        })
    }
    pub fn stop(&self) {
        unsafe {
            SetEvent(self.stop.as_raw_handle());
        }
    }

    /// Snapshot before delivering ETX, while intermediary shim processes
    /// still exist. Open handles identify this family even if PIDs get reused.
    pub fn prepare(&self) {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return;
        }
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = PROCESSENTRY32W {
            dwSize: mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        while ok != 0 {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
            ok = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
        }
        fn collect(parent: u32, children: &mut HashMap<u32, Vec<u32>>) -> Vec<Descendant> {
            children
                .remove(&parent)
                .unwrap_or_default()
                .into_iter()
                .map(|pid| {
                    let h = unsafe {
                        OpenProcess(
                            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                            0,
                            pid,
                        )
                    };
                    Descendant {
                        process: (!h.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(h) }),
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
            if unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT {
                let handles = [self.stop.as_raw_handle(), handle];
                if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) }
                    != WAIT_OBJECT_0 + 1
                {
                    return false;
                }
                let mut code = 0;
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
