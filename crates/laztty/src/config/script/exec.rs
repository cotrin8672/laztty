//! Asynchronous `exec` command runner for configuration scripts.

use laztty_win_ipc::process::job::{JobChild, JobObject, SpawnOptions};
use rune_psychoscript::{Completer, Data};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::{OsStr, OsString},
    io::{Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const MAX_CONCURRENT: usize = 8;
const MAX_QUEUE: usize = 256;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const OVER_LIMIT_STDOUT: u8 = 1;
const OVER_LIMIT_STDERR: u8 = 2;
const OVER_LIMIT_BUNDLE: u8 = 4;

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
    active: HashMap<u64, Option<Arc<JobObject>>>,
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
                Some((completer, "configuration is reloading".to_owned()))
            } else if inner.queue.len() >= MAX_QUEUE {
                Some((completer, format!("exec queue is full (limit {MAX_QUEUE})")))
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
        if let Some((completer, message)) = rejected {
            completer.reject(message);
        }
        for job in launch {
            self.launch(job);
        }
    }

    pub(crate) fn close(&self) {
        let (queued, jobs) = {
            let mut inner = lock(&self.inner);
            inner.closed = true;
            let queued: Vec<_> = inner.queue.drain(..).collect();
            let jobs: Vec<Arc<JobObject>> = inner.active.values().flatten().cloned().collect();
            (queued, jobs)
        };
        drop(queued);
        for job in jobs {
            let _ = job.terminate(1);
        }
    }

    fn launch(&self, job: Job) {
        let id = job.id;
        let manager = self.clone();
        let holder = Arc::new(Mutex::new(Some(job)));
        let runner = Arc::clone(&holder);
        let spawned = thread::Builder::new()
            .name("laztty script exec".into())
            .spawn(move || {
                if let Some(job) = lock(&runner).take() {
                    manager.run(job);
                }
            });
        if let Err(error) = spawned {
            let job = lock(&holder).take();
            let launch = self.release_slot(id);
            if let Some(job) = job {
                job.completer.reject(format!("exec thread: {error}"));
            }
            for job in launch {
                self.launch(job);
            }
        }
    }

    fn release_slot(&self, id: u64) -> Vec<Job> {
        let mut launch = Vec::new();
        let mut inner = lock(&self.inner);
        inner.active.remove(&id);
        while !inner.closed && inner.active.len() < MAX_CONCURRENT {
            let Some(next) = inner.queue.pop_front() else {
                break;
            };
            inner.active.insert(next.id, None);
            launch.push(next);
        }
        launch
    }

    fn register_job(&self, id: u64, job: Arc<JobObject>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return false;
        }
        inner.active.insert(id, Some(job));
        true
    }

    fn finish_job(&self, id: u64, completer: Completer, outcome: Result<Data, String>) {
        let closed = {
            let mut inner = lock(&self.inner);
            let closed = inner.closed;
            inner.active.remove(&id);
            let mut launch = Vec::new();
            while !closed && inner.active.len() < MAX_CONCURRENT {
                let Some(next) = inner.queue.pop_front() else {
                    break;
                };
                inner.active.insert(next.id, None);
                launch.push(next);
            }
            drop(inner);
            for job in launch {
                self.launch(job);
            }
            closed
        };
        if closed {
            drop(completer);
            return;
        }
        match outcome {
            Ok(data) => completer.complete(data),
            Err(message) => completer.reject(message),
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

pub(super) fn run_once(request: ExecRequest) -> Result<String, String> {
    let (code, stdout, stderr) = run_raw(None, &request)?;
    if code != 0 {
        return Err(format!("Bun exited with {code}: {stderr}"));
    }
    Ok(stdout)
}

fn run_command(manager: &ExecManager, id: u64, request: &ExecRequest) -> Result<Data, String> {
    let (code, stdout, stderr) = run_raw(Some((manager, id)), request)?;
    Ok(Data::Map(BTreeMap::from([
        ("code".into(), Data::Integer(code)),
        ("stdout".into(), Data::String(stdout)),
        ("stderr".into(), Data::String(stderr)),
    ])))
}

fn run_raw(
    owner: Option<(&ExecManager, u64)>,
    request: &ExecRequest,
) -> Result<(i64, String, String), String> {
    let Some(program) = request.command.first().filter(|arg| !arg.trim().is_empty()) else {
        return Err("exec command must include an executable".into());
    };
    let job =
        Arc::new(JobObject::kill_on_close().map_err(|error| format!("exec {program}: {error}"))?);
    let args: Vec<OsString> = request.command.iter().map(OsString::from).collect();
    let env: Vec<(OsString, OsString)> = request
        .env
        .iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect();
    let mut child = JobChild::spawn(
        &job,
        SpawnOptions {
            program: OsStr::new(program),
            args: &args,
            cwd: request.cwd.as_deref().map(Path::new),
            env: &env,
            stdin: request.stdin.is_some(),
            creation_flags: CREATE_NO_WINDOW,
        },
    )
    .map_err(|error| format!("exec {program}: {error}"))?;
    if let Some((manager, id)) = owner
        && !manager.register_job(id, Arc::clone(&job))
    {
        let _ = job.terminate(1);
        let _ = child.kill();
        return Err("configuration is reloading".into());
    }
    let stdin = request.stdin.as_ref().and_then(|_| child.take_stdin());
    if let Some(mut stdin) = stdin {
        let bytes = request
            .stdin
            .as_deref()
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        if let Err(error) = thread::Builder::new()
            .name("laztty script exec stdin".into())
            .spawn(move || {
                let _ = stdin.write_all(&bytes);
            })
        {
            terminate_child(&mut child, &job);
            let _ = child.wait();
            return Err(format!("exec stdin thread: {error}"));
        }
    }
    let over = Arc::new(AtomicU8::new(0));
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    for (stream, flag, tx, name) in [
        (
            child
                .take_stdout()
                .map(|stream| Box::new(stream) as Box<dyn Read + Send>),
            if owner.is_none() {
                OVER_LIMIT_BUNDLE
            } else {
                OVER_LIMIT_STDOUT
            },
            stdout_tx,
            "stdout",
        ),
        (
            child
                .take_stderr()
                .map(|stream| Box::new(stream) as Box<dyn Read + Send>),
            OVER_LIMIT_STDERR,
            stderr_tx,
            "stderr",
        ),
    ] {
        if let Err(error) = spawn_reader(stream, Arc::clone(&job), Arc::clone(&over), flag, tx) {
            terminate_child(&mut child, &job);
            let _ = child.wait();
            return Err(format!("exec {name} reader: {error}"));
        }
    }
    let deadline = Instant::now() + request.timeout;
    let status = match wait_with_deadline(&mut child, &job, &over, deadline) {
        Ok(status) => status,
        Err(error) => {
            terminate_child(&mut child, &job);
            let _ = child.wait();
            return Err(error);
        }
    };
    let _ = job.terminate(0);
    let stdout = read_output(&stdout_rx, &over, &job, deadline)?;
    let stderr = read_output(&stderr_rx, &over, &job, deadline)?;
    let code = i64::from(status);
    Ok((
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    ))
}

fn wait_with_deadline(
    child: &mut JobChild,
    job: &JobObject,
    over: &AtomicU8,
    deadline: Instant,
) -> Result<u32, String> {
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("exec wait: {error}"))?
        {
            return Ok(status);
        }
        if over.load(Ordering::Acquire) != 0 {
            terminate_child(child, job);
            let _ = child.wait();
            return Err(output_limit_message(over));
        }
        if Instant::now() >= deadline {
            terminate_child(child, job);
            let _ = child.wait();
            return Err("exec timed out".into());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn output_limit_message(over: &AtomicU8) -> String {
    match over.load(Ordering::Acquire) {
        OVER_LIMIT_BUNDLE => "Bun response exceeded 8 MiB".into(),
        OVER_LIMIT_STDOUT => "exec stdout exceeded 1 MiB".into(),
        OVER_LIMIT_STDERR => "exec stderr exceeded 1 MiB".into(),
        _ => "exec output exceeded 1 MiB".into(),
    }
}

fn read_output(
    rx: &mpsc::Receiver<Result<Vec<u8>, String>>,
    over: &AtomicU8,
    job: &JobObject,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    loop {
        if over.load(Ordering::Acquire) != 0 {
            let _ = job.terminate(1);
            return Err(output_limit_message(over));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining.min(POLL_INTERVAL)) {
            Ok(Ok(bytes)) => return Ok(bytes),
            Ok(Err(message)) => return Err(message),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                let _ = job.terminate(1);
                return Err("exec timed out".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return if over.load(Ordering::Acquire) != 0 {
                    Err(output_limit_message(over))
                } else {
                    Err("exec output reader stopped".into())
                };
            }
        }
    }
}

fn spawn_reader(
    stream: Option<Box<dyn Read + Send>>,
    job: Arc<JobObject>,
    over: Arc<AtomicU8>,
    flag: u8,
    tx: mpsc::Sender<Result<Vec<u8>, String>>,
) -> std::io::Result<()> {
    thread::Builder::new()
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
                        // JSON can expand one byte to six, plus dependency paths.
                        // The decoded bundle has its own 1 MiB limit.
                        let limit = if flag == OVER_LIMIT_BUNDLE {
                            8 * MAX_OUTPUT_BYTES
                        } else {
                            MAX_OUTPUT_BYTES
                        };
                        if bytes.len().saturating_add(read) > limit {
                            over.fetch_or(flag, Ordering::AcqRel);
                            let _ = job.terminate(1);
                            let _ = tx.send(Err(output_limit_message(&over)));
                            return;
                        }
                        bytes.extend_from_slice(&chunk[..read]);
                    }
                    Err(error) => {
                        let _ = job.terminate(1);
                        let _ = tx.send(Err(format!("exec read output: {error}")));
                        return;
                    }
                }
            }
        })
        .map(|_| ())
}

fn terminate_child(child: &mut JobChild, job: &JobObject) {
    let _ = job.terminate(1);
    let _ = child.kill();
}
