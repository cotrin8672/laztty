//! Asynchronous `exec` command runner for configuration scripts.

use rune_psychoscript::{Completer, Data};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_CONCURRENT: usize = 8;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const OVER_LIMIT_STDOUT: u8 = 1;
const OVER_LIMIT_STDERR: u8 = 2;

#[derive(Clone, Debug)]
pub(crate) struct ExecRequest {
    pub command: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<String>,
    pub timeout: Duration,
}

struct Job {
    id: u64,
    request: ExecRequest,
    completer: Completer,
}

struct Inner {
    closed: bool,
    next_id: u64,
    active: HashMap<u64, Option<u32>>,
    queue: VecDeque<Job>,
}

#[derive(Clone)]
pub(crate) struct ExecManager {
    inner: Arc<Mutex<Inner>>,
}

impl Default for ExecManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecManager {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                closed: false,
                next_id: 0,
                active: HashMap::new(),
                queue: VecDeque::new(),
            })),
        }
    }

    pub(crate) fn submit(&self, request: ExecRequest, completer: Completer) {
        let mut launch = Vec::new();
        let rejected = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                Some(completer)
            } else {
                inner.next_id = inner.next_id.wrapping_add(1);
                let id = inner.next_id;
                inner.queue.push_back(Job {
                    id,
                    request,
                    completer,
                });
                while inner.active.len() < MAX_CONCURRENT {
                    let Some(job) = inner.queue.pop_front() else {
                        break;
                    };
                    inner.active.insert(job.id, None);
                    launch.push(job);
                }
                None
            }
        };
        if let Some(completer) = rejected {
            completer.reject("configuration is reloading");
        }
        for job in launch {
            self.launch(job);
        }
    }

    pub(crate) fn close(&self) {
        let (queued, pids) = {
            let mut inner = lock(&self.inner);
            inner.closed = true;
            let queued: Vec<_> = inner.queue.drain(..).collect();
            let pids: Vec<u32> = inner.active.values().flatten().copied().collect();
            (queued, pids)
        };
        drop(queued);
        for pid in pids {
            terminate_tree(pid);
        }
    }

    fn launch(&self, job: Job) {
        let manager = self.clone();
        let _ = thread::Builder::new()
            .name("laztty script exec".into())
            .spawn(move || manager.run(job));
    }

    fn register_pid(&self, id: u64, pid: u32) -> bool {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return false;
        }
        inner.active.insert(id, Some(pid));
        true
    }

    fn finish_job(&self, id: u64, completer: Completer, outcome: Result<Data, String>) {
        match outcome {
            Ok(data) => completer.complete(data),
            Err(message) => completer.reject(message),
        }
        let mut launch = Vec::new();
        {
            let mut inner = lock(&self.inner);
            inner.active.remove(&id);
            while !inner.closed && inner.active.len() < MAX_CONCURRENT {
                let Some(next) = inner.queue.pop_front() else {
                    break;
                };
                inner.active.insert(next.id, None);
                launch.push(next);
            }
        }
        for job in launch {
            self.launch(job);
        }
    }

    fn run(self, job: Job) {
        let outcome = run_command(&self, job.id, &job.request);
        self.finish_job(job.id, job.completer, outcome);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn run_command(manager: &ExecManager, id: u64, request: &ExecRequest) -> Result<Data, String> {
    let Some(program) = request.command.first().filter(|arg| !arg.trim().is_empty()) else {
        return Err("exec command must include an executable".into());
    };
    let mut command = Command::new(program);
    command.args(&request.command[1..]);
    if let Some(cwd) = &request.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &request.env {
        command.env(key, value);
    }
    if request.stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("exec {program}: {error}"))?;
    let pid = child.id();
    if !manager.register_pid(id, pid) {
        terminate_child(&mut child, pid);
        return Err("configuration is reloading".into());
    }
    let stdin = request.stdin.as_ref().and_then(|_| child.stdin.take());
    if let Some(mut stdin) = stdin {
        let bytes = request
            .stdin
            .as_deref()
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        let _ = thread::Builder::new()
            .name("laztty script exec stdin".into())
            .spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
    }
    let over = Arc::new(AtomicU8::new(0));
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    spawn_reader(
        child.stdout.take(),
        pid,
        Arc::clone(&over),
        OVER_LIMIT_STDOUT,
        stdout_tx,
    );
    spawn_reader(
        child.stderr.take(),
        pid,
        Arc::clone(&over),
        OVER_LIMIT_STDERR,
        stderr_tx,
    );
    let deadline = Instant::now() + request.timeout;
    let status = match wait_with_deadline(&mut child, pid, &over, deadline) {
        Ok(status) => status,
        Err(error) => {
            terminate_child(&mut child, pid);
            let _ = child.wait();
            return Err(error);
        }
    };
    let stdout = read_output(&stdout_rx, &over, pid, deadline)?;
    let stderr = read_output(&stderr_rx, &over, pid, deadline)?;
    let code = status.code().map_or(-1, i64::from);
    let mut map = BTreeMap::new();
    map.insert("code".into(), Data::Integer(code));
    map.insert(
        "stdout".into(),
        Data::String(String::from_utf8_lossy(&stdout).into_owned()),
    );
    map.insert(
        "stderr".into(),
        Data::String(String::from_utf8_lossy(&stderr).into_owned()),
    );
    Ok(Data::Map(map))
}

fn wait_with_deadline(
    child: &mut Child,
    pid: u32,
    over: &AtomicU8,
    deadline: Instant,
) -> Result<std::process::ExitStatus, String> {
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("exec wait: {error}"))?
        {
            return Ok(status);
        }
        if over.load(Ordering::Acquire) != 0 {
            terminate_child(child, pid);
            let _ = child.wait();
            return Err(output_limit_message(over));
        }
        if Instant::now() >= deadline {
            terminate_child(child, pid);
            let _ = child.wait();
            return Err("exec timed out".into());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn output_limit_message(over: &AtomicU8) -> String {
    match over.load(Ordering::Acquire) & (OVER_LIMIT_STDOUT | OVER_LIMIT_STDERR) {
        OVER_LIMIT_STDOUT => "exec stdout exceeded 1 MiB".into(),
        OVER_LIMIT_STDERR => "exec stderr exceeded 1 MiB".into(),
        _ => "exec output exceeded 1 MiB".into(),
    }
}

fn read_output(
    rx: &mpsc::Receiver<Result<Vec<u8>, ()>>,
    over: &AtomicU8,
    pid: u32,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    loop {
        if over.load(Ordering::Acquire) != 0 {
            terminate_tree(pid);
            return Err(output_limit_message(over));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining.min(POLL_INTERVAL)) {
            Ok(Ok(bytes)) => return Ok(bytes),
            Ok(Err(())) => return Err(output_limit_message(over)),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                terminate_tree(pid);
                return Err("exec timed out".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return if over.load(Ordering::Acquire) != 0 {
                    Err(output_limit_message(over))
                } else {
                    Ok(Vec::new())
                };
            }
        }
    }
}

fn spawn_reader(
    stream: Option<impl Read + Send + 'static>,
    pid: u32,
    over: Arc<AtomicU8>,
    flag: u8,
    tx: mpsc::Sender<Result<Vec<u8>, ()>>,
) {
    let _ = thread::Builder::new()
        .name("laztty script exec output".into())
        .spawn(move || {
            let Some(mut stream) = stream else {
                let _ = tx.send(Ok(Vec::new()));
                return;
            };
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => {
                        let _ = tx.send(Ok(bytes));
                        return;
                    }
                    Ok(read) => {
                        if bytes.len().saturating_add(read) > MAX_OUTPUT_BYTES {
                            over.fetch_or(flag, Ordering::AcqRel);
                            terminate_tree(pid);
                            let _ = tx.send(Err(()));
                            return;
                        }
                        bytes.extend_from_slice(&chunk[..read]);
                    }
                    Err(_) => {
                        let _ = tx.send(Ok(bytes));
                        return;
                    }
                }
            }
        });
}

fn terminate_child(child: &mut Child, pid: u32) {
    terminate_tree(pid);
    let _ = child.kill();
}

fn terminate_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let mut kill = Command::new("taskkill.exe");
        kill.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(mut child) = kill.spawn() {
            let _ = child.wait();
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}
