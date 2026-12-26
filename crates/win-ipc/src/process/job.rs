//! Windows Job Object ownership for child process trees.
use crate::security::checked;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{from_ref, null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Pipes::CreatePipe,
        Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            INFINITE, InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

/// A Job Object that kills every assigned process when its last handle closes.
pub struct JobObject(OwnedHandle);

impl JobObject {
    pub fn kill_on_close() -> io::Result<Self> {
        // SAFETY: Null attributes and name create an anonymous job object.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a new owned handle.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job` is valid and `limits` matches the requested info class.
        checked(unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })?;
        Ok(job)
    }

    pub fn assign(&self, process: &OwnedHandle) -> io::Result<()> {
        // SAFETY: Both handles are valid.
        checked(unsafe {
            AssignProcessToJobObject(self.0.as_raw_handle(), process.as_raw_handle())
        })
    }

    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: `self.0` is a valid job handle.
        checked(unsafe { TerminateJobObject(self.0.as_raw_handle(), exit_code) })
    }
}

/// Inputs for spawning a suspended child, assigning it to a job, then resuming it.
pub struct SpawnOptions<'a> {
    pub program: &'a OsStr,
    /// Full argv including argv[0].
    pub args: &'a [OsString],
    pub cwd: Option<&'a Path>,
    pub env: &'a [(OsString, OsString)],
    pub stdin: bool,
    pub creation_flags: u32,
}

/// A child process owned by a [`JobObject`] with piped standard streams.
pub struct JobChild {
    process: OwnedHandle,
    pid: u32,
    stdin: Option<File>,
    stdout: Option<File>,
    stderr: Option<File>,
}

struct Attributes(Vec<usize>);

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: The allocation is still live and has not been resized.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

fn inheritable(file: &File) -> io::Result<()> {
    // SAFETY: The handle stays open until the child has inherited it.
    checked(unsafe {
        SetHandleInformation(
            file.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    })
}

fn pipe() -> io::Result<(File, File)> {
    let mut read = null_mut();
    let mut write = null_mut();
    // SAFETY: Null attributes create non-inheritable handles; both out-pointers are valid.
    checked(unsafe { CreatePipe(&mut read, &mut write, null(), 0) })?;
    // SAFETY: CreatePipe returned two distinct owned handles.
    let read = unsafe { File::from_raw_handle(read) };
    // SAFETY: CreatePipe returned two distinct owned handles.
    let write = unsafe { File::from_raw_handle(write) };
    Ok((read, write))
}

fn env_key_eq(a: &OsStr, b: &OsStr) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

fn environment_block(overrides: &[(OsString, OsString)]) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    for (key, value) in overrides {
        vars.retain(|(existing, _)| !env_key_eq(existing, key));
        vars.push((key.clone(), value.clone()));
    }
    let mut block = Vec::new();
    for (key, value) in vars {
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

impl JobChild {
    pub fn spawn(job: &JobObject, options: SpawnOptions<'_>) -> io::Result<Self> {
        let (_exe, mut command) = laztty_win_argv::encode(options.program, options.args, false)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        let (stdin_read, stdin_write) = if options.stdin {
            let (read, write) = pipe()?;
            inheritable(&read)?;
            (read, Some(write))
        } else {
            let null = File::open("NUL")?;
            inheritable(&null)?;
            (null, None)
        };
        let (stdout_read, stdout_write) = pipe()?;
        inheritable(&stdout_write)?;
        let (stderr_read, stderr_write) = pipe()?;
        inheritable(&stderr_write)?;
        let handles: [HANDLE; 3] = [
            stdin_read.as_raw_handle(),
            stdout_write.as_raw_handle(),
            stderr_write.as_raw_handle(),
        ];
        let mut bytes = 0;
        // SAFETY: The null-list sizing call fails by design and writes the size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::other("missing process attribute list size"));
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: The buffer holds at least the requested number of aligned bytes.
        checked(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
        })?;
        let mut attributes = Attributes(storage);
        let list = attributes.0.as_mut_ptr().cast();
        // SAFETY: The list has one slot and the handles array outlives the attribute guard.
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
                hStdError: handles[2],
                ..Default::default()
            },
            lpAttributeList: list,
        };
        let environment = environment_block(options.env);
        let cwd = options.cwd.map(|path| {
            let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
            let mut wide: Vec<u16> = absolute.as_os_str().encode_wide().collect();
            wide.push(0);
            wide
        });
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: Buffers are terminated and live through CreateProcessW; startup is extended.
        checked(unsafe {
            CreateProcessW(
                null(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_UNICODE_ENVIRONMENT
                    | CREATE_SUSPENDED
                    | options.creation_flags,
                environment.as_ptr().cast(),
                cwd.as_ref().map_or(null(), |path| path.as_ptr()),
                from_ref(&startup).cast(),
                &mut child,
            )
        })?;
        // SAFETY: CreateProcessW succeeded and initialized both handles as owned.
        let process = unsafe { OwnedHandle::from_raw_handle(child.hProcess) };
        // SAFETY: CreateProcessW succeeded and initialized the thread handle as owned.
        let thread = unsafe { OwnedHandle::from_raw_handle(child.hThread) };
        if let Err(error) = job.assign(&process).and_then(|()| {
            // SAFETY: `thread` is the live primary thread handle returned by CreateProcessW.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }) {
            // SAFETY: `process` is our still-suspended child process handle.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            // SAFETY: `process` is a live process handle.
            unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
            return Err(error);
        }
        drop(thread);
        drop(stdin_read);
        drop(stdout_write);
        drop(stderr_write);
        Ok(Self {
            process,
            pid: child.dwProcessId,
            stdin: stdin_write,
            stdout: Some(stdout_read),
            stderr: Some(stderr_read),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<File> {
        self.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<File> {
        self.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<File> {
        self.stderr.take()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<u32>> {
        // SAFETY: `process` is a live process handle and a zero timeout only polls its state.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut code = 0;
        // SAFETY: `process` is a live process handle and `code` is a valid out-pointer.
        checked(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) })?;
        Ok(Some(code))
    }

    pub fn wait(&mut self) -> io::Result<u32> {
        // SAFETY: `process` is a live process handle.
        let status = unsafe { WaitForSingleObject(self.process.as_raw_handle(), INFINITE) };
        if status != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        self.try_wait()?
            .ok_or_else(|| io::Error::other("process has no exit code"))
    }

    pub fn kill(&mut self) -> io::Result<()> {
        // SAFETY: `process` is a live process handle.
        checked(unsafe { TerminateProcess(self.process.as_raw_handle(), 1) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    fn ping() -> (OsString, Vec<OsString>) {
        let program = OsString::from("cmd.exe");
        let args = vec![
            program.clone(),
            OsString::from("/d"),
            OsString::from("/c"),
            OsString::from("ping -n 30 127.0.0.1 >nul"),
        ];
        (program, args)
    }

    fn spawn_ping(job: &JobObject) -> JobChild {
        let (program, args) = ping();
        JobChild::spawn(
            job,
            SpawnOptions {
                program: &program,
                args: &args,
                cwd: None,
                env: &[],
                stdin: false,
                creation_flags: CREATE_NO_WINDOW,
            },
        )
        .unwrap()
    }

    fn wait_exit(child: &mut JobChild) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn exit_code_259_is_reported_as_exited() {
        let job = JobObject::kill_on_close().unwrap();
        let program = OsString::from("cmd.exe");
        let args = vec![
            program.clone(),
            OsString::from("/d"),
            OsString::from("/c"),
            OsString::from("exit 259"),
        ];
        let mut child = JobChild::spawn(
            &job,
            SpawnOptions {
                program: &program,
                args: &args,
                cwd: None,
                env: &[],
                stdin: false,
                creation_flags: CREATE_NO_WINDOW,
            },
        )
        .unwrap();
        assert_eq!(
            child.wait().unwrap(),
            259,
            "a child whose exit code equals STILL_ACTIVE must not stay running"
        );
    }

    #[test]
    fn terminate_kills_the_assigned_child() {
        let job = JobObject::kill_on_close().unwrap();
        let mut child = spawn_ping(&job);
        job.terminate(1).unwrap();
        assert!(wait_exit(&mut child));
    }

    #[test]
    fn closing_the_job_kills_the_child() {
        let job = JobObject::kill_on_close().unwrap();
        let mut child = spawn_ping(&job);
        drop(job);
        assert!(wait_exit(&mut child));
    }

    const HELPER_ENV: &str = "LAZTTY_TEST_JOB_HELPER";
    const PID_FILE_ENV: &str = "LAZTTY_TEST_JOB_PID_FILE";

    #[test]
    fn grandchild_helper() {
        if std::env::var_os(HELPER_ENV).is_none() {
            return;
        }
        let pid_file = std::env::var_os(PID_FILE_ENV).unwrap();
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::fs::write(pid_file, child.id().to_string()).unwrap();
        thread::sleep(Duration::from_secs(30));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn terminating_the_job_kills_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let exe = std::env::current_exe().unwrap();
        let program = exe.as_os_str().to_owned();
        let args = vec![
            program.clone(),
            OsString::from("--exact"),
            OsString::from("process::job::tests::grandchild_helper"),
            OsString::from("--nocapture"),
        ];
        let env = vec![
            (OsString::from(HELPER_ENV), OsString::from("1")),
            (
                OsString::from(PID_FILE_ENV),
                pid_file.as_os_str().to_owned(),
            ),
        ];
        let job = JobObject::kill_on_close().unwrap();
        let mut child = JobChild::spawn(
            &job,
            SpawnOptions {
                program: &program,
                args: &args,
                cwd: None,
                env: &env,
                stdin: false,
                creation_flags: CREATE_NO_WINDOW,
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pid_file.exists() {
            assert!(
                Instant::now() < deadline,
                "helper did not write grandchild pid"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        job.terminate(1).unwrap();
        assert!(wait_exit(&mut child));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match crate::process::poll_exit(pid) {
                Ok(crate::process::ProcessState::Exited) | Err(_) => break,
                Ok(crate::process::ProcessState::Running) => {
                    assert!(
                        Instant::now() < deadline,
                        "grandchild survived job termination"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(other) => panic!("unexpected grandchild state: {other:?}"),
            }
        }
    }
}
