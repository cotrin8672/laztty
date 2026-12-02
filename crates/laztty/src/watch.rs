use anyhow::{Context, Result};
use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::null,
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{Foundation::*, Storage::FileSystem::*, System::Threading::*};

pub struct ConfigWatcher {
    stop: HANDLE,
    worker: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    pub fn new(path: &Path, changed: impl Fn() + Send + 'static) -> Result<Self> {
        let parent = path
            .parent()
            .context("config path has no parent")?
            .to_owned();
        let stop = unsafe { CreateEventW(null(), 1, 0, null()) };
        if stop.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let event = stop as usize;
        let worker = thread::Builder::new()
            .name("laztty-config".into())
            .spawn(move || {
                let stop = event as HANDLE;
                loop {
                    let Some(dir) = parent.ancestors().find(|dir| dir.is_dir()) else {
                        return;
                    };
                    let name: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
                    let flags = if dir == parent {
                        FILE_NOTIFY_CHANGE_LAST_WRITE
                            | FILE_NOTIFY_CHANGE_SIZE
                            | FILE_NOTIFY_CHANGE_FILE_NAME
                    } else {
                        FILE_NOTIFY_CHANGE_DIR_NAME
                    };
                    unsafe {
                        let change = FindFirstChangeNotificationW(name.as_ptr(), 0, flags);
                        if change == INVALID_HANDLE_VALUE {
                            if WaitForSingleObject(stop, 1000) == WAIT_TIMEOUT {
                                continue;
                            }
                            return;
                        }
                        if dir != parent && parent.ancestors().find(|d| d.is_dir()) != Some(dir) {
                            FindCloseChangeNotification(change);
                            continue;
                        }
                        // Check after arming, closing the gap between parsing and registration.
                        changed();
                        let handles = [stop, change];
                        loop {
                            if WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE)
                                != WAIT_OBJECT_0 + 1
                            {
                                FindCloseChangeNotification(change);
                                return;
                            }
                            if FindNextChangeNotification(change) == 0
                                || !dir.is_dir()
                                || (dir != parent
                                    && parent.ancestors().find(|d| d.is_dir()) != Some(dir))
                            {
                                break;
                            }
                            changed();
                        }
                        FindCloseChangeNotification(change);
                    }
                }
            });
        match worker {
            Ok(worker) => Ok(Self {
                stop,
                worker: Some(worker),
            }),
            Err(e) => {
                unsafe {
                    CloseHandle(stop);
                }
                Err(e.into())
            }
        }
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        unsafe {
            SetEvent(self.stop);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        unsafe {
            CloseHandle(self.stop);
        }
    }
}
