mod stream;

use std::{
    cell::RefCell,
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use cap_std::fs::Dir;
use laztty_surface::WebviewAsset;
use percent_encoding::percent_decode_str;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Deferral, ICoreWebView2Environment, ICoreWebView2WebResourceRequestedEventArgs,
};
use windows::core::{HSTRING, Result};

use self::stream::Body;

const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;
const ASSET_WORKERS: usize = 4;
const MAX_ASSET_WORK: usize = 256;
const MAX_PAGE_REQUESTS: usize = 128;

pub(crate) enum AssetSource {
    Directory(Dir),
    Inline(Arc<Vec<u8>>),
}

struct Asset {
    content_type: String,
    length: u64,
    body: Option<Body>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum AssetError {
    #[error("Forbidden")]
    Forbidden,
    #[error("Not Found")]
    Missing,
    #[error("Content Too Large")]
    TooLarge,
}

impl AssetError {
    fn status_code(&self) -> i32 {
        match self {
            Self::Forbidden => 403,
            Self::Missing => 404,
            Self::TooLarge => 413,
        }
    }
}

impl AssetSource {
    fn open(&self, path: &str, head: bool) -> std::result::Result<Asset, AssetError> {
        let path = relative_path(path)?;
        match self {
            Self::Inline(html) if path == Path::new("index.html") => Ok(Asset {
                content_type: "text/html; charset=utf-8".into(),
                length: html.len() as u64,
                body: (!head).then(|| Body::Inline(html.clone())),
            }),
            Self::Inline(_) => Err(AssetError::Missing),
            Self::Directory(directory) => {
                // Open relative to the retained directory handle so symlinks and
                // junctions cannot substitute a file outside the registration.
                let file = directory.open(&path).map_err(|error| match error.kind() {
                    io::ErrorKind::PermissionDenied => AssetError::Forbidden,
                    _ => AssetError::Missing,
                })?;
                let metadata = file.metadata().map_err(|_| AssetError::Missing)?;
                if !metadata.is_file() {
                    return Err(AssetError::Missing);
                }
                if metadata.len() > MAX_ASSET_BYTES {
                    return Err(AssetError::TooLarge);
                }
                Ok(Asset {
                    content_type: mime_guess::from_path(&path)
                        .first_or_octet_stream()
                        .to_string(),
                    length: metadata.len(),
                    body: (!head).then(|| Body::File(Arc::new(file.into_std()))),
                })
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ResourceResponses {
    pending: RefCell<Vec<PendingResponse>>,
}

impl ResourceResponses {
    pub(super) fn request(
        &self,
        args: ICoreWebView2WebResourceRequestedEventArgs,
        environment: &ICoreWebView2Environment,
        method: &str,
        asset: Option<(Arc<AssetSource>, String)>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<()> {
        let head = match method {
            "GET" => false,
            "HEAD" => true,
            _ => return respond(&args, environment, (405, "Method Not Allowed"), None),
        };
        let Some((source, path)) = asset else {
            return respond(&args, environment, (404, "Not Found"), None);
        };
        if matches!(&*source, AssetSource::Inline(_)) {
            return respond_with_asset(&args, environment, source.open(&path, head));
        }
        let Some((pool, permit)) = self.reserve_work() else {
            return respond(&args, environment, (503, "Service Unavailable"), None);
        };
        // SAFETY: `args` is a live COM event-args pointer on this STA.
        let deferral = Deferral(unsafe { args.GetDeferral()? });
        let (send, receive) = mpsc::channel();
        let pending = Arc::new(());
        let request_lifetime = Arc::downgrade(&pending);
        self.pending.borrow_mut().push(PendingResponse {
            _lifetime: pending,
            receive,
            _deferral: deferral,
            args,
            environment: environment.clone(),
        });
        pool.spawn(move || {
            let _permit = permit;
            // Once a page is gone, skip its requests that are still queued.
            if request_lifetime.upgrade().is_some() && send.send(source.open(&path, head)).is_ok() {
                wake();
            }
        });
        Ok(())
    }

    fn reserve_work(&self) -> Option<(&'static AssetPool, WorkPermit)> {
        static POOL: OnceLock<Option<AssetPool>> = OnceLock::new();
        if self.pending.borrow().len() >= MAX_PAGE_REQUESTS {
            return None;
        }
        let pool = POOL
            .get_or_init(|| {
                AssetPool::new(ASSET_WORKERS)
                    .map_err(|error| tracing::warn!("start WebView asset workers: {error}"))
                    .ok()
            })
            .as_ref()?;
        Some((pool, WorkPermit::acquire()?))
    }

    pub(super) fn poll(&self) {
        let mut pending = self.pending.take();
        pending.retain(|request| {
            let result = match request.receive.try_recv() {
                Ok(asset) => respond_with_asset(&request.args, &request.environment, asset),
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => respond(
                    &request.args,
                    &request.environment,
                    (503, "Service Unavailable"),
                    None,
                ),
            };
            if let Err(error) = result {
                tracing::warn!("respond to WebView2 asset request: {error}");
            }
            false
        });
        let mut current = self.pending.borrow_mut();
        pending.append(&mut current);
        *current = pending;
    }

    pub(super) fn cancel(&self) {
        drop(self.pending.take());
    }
}

struct PendingResponse {
    // Cancel queued work and detach the receiver before completing the deferral.
    _lifetime: Arc<()>,
    receive: mpsc::Receiver<std::result::Result<Asset, AssetError>>,
    _deferral: Deferral,
    args: ICoreWebView2WebResourceRequestedEventArgs,
    environment: ICoreWebView2Environment,
}

struct Deferral(ICoreWebView2Deferral);

impl Drop for Deferral {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live `ICoreWebView2Deferral` completed once on the WebView2 STA.
        let _ = unsafe { self.0.Complete() };
    }
}

struct AssetPool {
    shared: Arc<AssetPoolQueue>,
    workers: Vec<thread::JoinHandle<()>>,
}

struct AssetPoolState {
    jobs: VecDeque<Box<dyn FnOnce() + Send>>,
    closed: bool,
}

struct AssetPoolQueue {
    state: Mutex<AssetPoolState>,
    available: Condvar,
}

impl AssetPool {
    fn new(num_threads: usize) -> io::Result<Self> {
        let shared = Arc::new(AssetPoolQueue {
            state: Mutex::new(AssetPoolState {
                jobs: VecDeque::new(),
                closed: false,
            }),
            available: Condvar::new(),
        });
        let mut workers = Vec::with_capacity(num_threads);
        for index in 0..num_threads {
            let queue = shared.clone();
            let handle = thread::Builder::new()
                .name(format!("webview-assets-{index}"))
                .spawn(move || worker_loop(&queue));
            match handle {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    shared.close();
                    for worker in workers {
                        let _ = worker.join();
                    }
                    return Err(error);
                }
            }
        }
        Ok(Self { shared, workers })
    }

    fn spawn(&self, job: impl FnOnce() + Send + 'static) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.jobs.push_back(Box::new(job));
        self.shared.available.notify_one();
    }
}

impl AssetPoolQueue {
    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        self.available.notify_all();
    }
}

impl Drop for AssetPool {
    fn drop(&mut self) {
        self.shared.close();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn worker_loop(queue: &AssetPoolQueue) {
    loop {
        let job = {
            let mut state = queue.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = state.jobs.pop_front() {
                    break Some(job);
                }
                if state.closed {
                    break None;
                }
                state = queue
                    .available
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(job) = job else {
            return;
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
    }
}

static ASSET_WORK: AtomicUsize = AtomicUsize::new(0);

struct WorkPermit {
    counter: &'static AtomicUsize,
}

impl WorkPermit {
    fn acquire() -> Option<Self> {
        Self::acquire_from(&ASSET_WORK, MAX_ASSET_WORK)
    }

    fn acquire_from(counter: &'static AtomicUsize, limit: usize) -> Option<Self> {
        counter
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < limit).then_some(count + 1)
            })
            .ok()?;
        Some(Self { counter })
    }
}

impl Drop for WorkPermit {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

fn respond_with_asset(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    environment: &ICoreWebView2Environment,
    asset: std::result::Result<Asset, AssetError>,
) -> Result<()> {
    match asset {
        Ok(asset) => respond(args, environment, (200, "OK"), Some(asset)),
        Err(error) => {
            let reason = error.to_string();
            respond(args, environment, (error.status_code(), &reason), None)
        }
    }
}

fn respond(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    environment: &ICoreWebView2Environment,
    (status, reason): (i32, &str),
    asset: Option<Asset>,
) -> Result<()> {
    let (content_type, length, stream) = match asset {
        Some(Asset {
            content_type,
            length,
            body,
        }) => (
            content_type,
            length,
            body.map(|body| body.into_stream(length)),
        ),
        None => ("text/plain".into(), 0, None),
    };
    let headers = HSTRING::from(format!(
        "Content-Type: {content_type}\r\nContent-Length: {length}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store"
    ));
    // SAFETY: `environment`, `args`, and `stream` are live COM objects on the WebView2 STA.
    unsafe {
        let response = environment.CreateWebResourceResponse(
            stream.as_ref(),
            status,
            &HSTRING::from(reason),
            &headers,
        )?;
        args.SetResponse(&response)
    }
}

fn relative_path(path: &str) -> std::result::Result<PathBuf, AssetError> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = if path.is_empty() { "index.html" } else { path };
    let mut relative = PathBuf::new();
    for segment in path.split('/') {
        let bytes = segment.as_bytes();
        if bytes.iter().enumerate().any(|(index, byte)| {
            *byte == b'%'
                && !bytes
                    .get(index + 1..index + 3)
                    .is_some_and(|suffix| suffix.iter().all(u8::is_ascii_hexdigit))
        }) {
            return Err(AssetError::Forbidden);
        }
        let segment = percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| AssetError::Forbidden)?;
        if segment.is_empty()
            || segment.contains(['/', '\\', ':'])
            || segment.ends_with(['.', ' '])
            || segment.chars().any(char::is_control)
            || !WebviewAsset::is_safe_relative_path(Path::new(segment.as_ref()))
        {
            return Err(AssetError::Forbidden);
        }
        relative.push(segment.as_ref());
    }
    Ok(relative)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::io::Write;
    use windows::{
        Win32::{
            Foundation::{S_FALSE, S_OK},
            System::Com::{
                IAgileObject, STATFLAG_NONAME, STATSTG, STREAM_SEEK_CUR, STREAM_SEEK_END,
                STREAM_SEEK_SET,
            },
        },
        core::Interface,
    };

    #[test]
    fn decodes_nested_paths_once_and_keeps_windows_paths_relative() {
        assert_eq!(relative_path("/").unwrap(), Path::new("index.html"));
        assert_eq!(
            relative_path("/assets/%E6%97%A5%E6%9C%AC%20%252F.js").unwrap(),
            Path::new("assets").join("日本 %2F.js")
        );
        for path in [
            "/a/%2e%2e/x",
            "/a%2fb",
            "/a%5cb",
            "/C:%5csecret",
            "/a.js:stream",
            "/..%20/secret",
            "/a/%xx",
            "/a/%ff",
            "//x",
        ] {
            assert_eq!(relative_path(path), Err(AssetError::Forbidden), "{path}");
        }
    }

    #[test]
    fn inline_is_memory_only_and_directory_uses_mime() -> anyhow::Result<()> {
        let bytes = Arc::new(b"<p>inline".to_vec());
        let assets = AssetSource::Inline(bytes.clone());
        let html = assets.open("/index.html", false).unwrap();
        assert!(matches!(html.body, Some(Body::Inline(body)) if Arc::ptr_eq(&body, &bytes)));
        assert_eq!(html.length, bytes.len() as u64);
        assert_eq!(html.content_type, "text/html; charset=utf-8");
        assert!(matches!(
            assets.open("/other.html", false),
            Err(AssetError::Missing)
        ));

        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("nested"))?;
        std::fs::write(root.path().join("nested/test.css"), b"body { color: red }")?;
        let assets =
            AssetSource::Directory(Dir::open_ambient_dir(root.path(), ambient_authority())?);
        assert_eq!(
            assets.open("/nested/test.css", false).unwrap().content_type,
            "text/css"
        );
        Ok(())
    }

    #[test]
    fn refuses_directory_links_to_files_outside_the_root() -> anyhow::Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path().join("root");
        std::fs::create_dir(&root)?;
        let outside = workspace.path().join("outside.css");
        std::fs::write(&outside, b"outside")?;
        if let Err(error) = std::os::windows::fs::symlink_file(&outside, root.join("link.css")) {
            // Local security policy can forbid creating new symbolic links.
            if error.raw_os_error() == Some(1314) {
                eprintln!("current Windows process cannot create symbolic links");
                return Ok(());
            }
            return Err(error.into());
        }
        let assets = AssetSource::Directory(Dir::open_ambient_dir(root, ambient_authority())?);
        assert!(assets.open("/link.css", false).is_err());
        Ok(())
    }

    #[test]
    fn head_has_length_only_and_file_stream_caps_growth() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("later.txt");
        let assets =
            AssetSource::Directory(Dir::open_ambient_dir(root.path(), ambient_authority())?);
        assert!(matches!(
            assets.open("/later.txt", false),
            Err(AssetError::Missing)
        ));
        std::fs::write(&path, b"data")?;

        let head = assets.open("/later.txt", true).unwrap();
        assert_eq!(head.length, 4);
        assert!(head.body.is_none());
        let get = assets.open("/later.txt", false).unwrap();
        assert_eq!(get.length, head.length);
        let stream = get.body.unwrap().into_stream(get.length);
        assert!(stream.cast::<IAgileObject>().is_ok());

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(b"more")?;
        let mut stat = STATSTG::default();
        // SAFETY: `stream` is a live COM `IStream` and `stat` is a valid out-pointer.
        unsafe { stream.Stat(&mut stat, STATFLAG_NONAME)? };
        assert_eq!(stat.cbSize, 4);
        let mut bytes = [0u8; 8];
        let mut count = 0;
        assert_eq!(
            // SAFETY: `bytes` has 8 writable bytes and `count` is a valid out-pointer.
            unsafe { stream.Read(bytes.as_mut_ptr().cast(), 8, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 4);
        assert_eq!(&bytes[..4], b"data");

        // SAFETY: `stream` is a live COM `IStream`.
        let copy = unsafe { stream.Clone()? };
        // SAFETY: `copy` is a live COM `IStream`.
        unsafe { copy.Seek(1, STREAM_SEEK_SET, None)? };
        assert_eq!(
            // SAFETY: `bytes` has at least 3 writable bytes and `count` is a valid out-pointer.
            unsafe { copy.Read(bytes.as_mut_ptr().cast(), 3, Some(&mut count)) },
            S_OK
        );
        assert_eq!(count, 3);
        assert_eq!(&bytes[..3], b"ata");
        assert_eq!(
            // SAFETY: `bytes` has at least 1 writable byte and `count` is a valid out-pointer.
            unsafe { stream.Read(bytes.as_mut_ptr().cast(), 1, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn asset_stream_reads_large_files_and_inline_chunks_across_scratch_boundaries()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("big.bin");
        let payload: Vec<u8> = (0..40_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload)?;

        let assets =
            AssetSource::Directory(Dir::open_ambient_dir(root.path(), ambient_authority())?);
        let file_stream = assets
            .open("/big.bin", false)
            .unwrap()
            .body
            .unwrap()
            .into_stream(payload.len() as u64);
        let mut out = vec![0xAAu8; payload.len() + 16];
        let mut count = 0;
        assert_eq!(
            // SAFETY: `out` has `out.len()` writable bytes and `count` is a valid out-pointer.
            unsafe {
                file_stream.Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut count))
            },
            S_FALSE
        );
        assert_eq!(count as usize, payload.len());
        assert_eq!(&out[..payload.len()], payload.as_slice());

        let inline_stream =
            Body::Inline(Arc::new(payload.clone())).into_stream(payload.len() as u64 + 100);
        let mut part = vec![0u8; 20_000];
        assert_eq!(
            // SAFETY: `part` has at least 20_000 writable bytes and `count` is a valid out-pointer.
            unsafe { inline_stream.Read(part.as_mut_ptr().cast(), 20_000, Some(&mut count)) },
            S_OK
        );
        assert_eq!(count, 20_000);
        assert_eq!(part.as_slice(), &payload[..20_000]);

        // SAFETY: `inline_stream` is a live COM `IStream`.
        unsafe { inline_stream.Seek(payload.len() as i64 + 10, STREAM_SEEK_SET, None)? };
        assert_eq!(
            // SAFETY: `part` has at least 16 writable bytes and `count` is a valid out-pointer.
            unsafe { inline_stream.Read(part.as_mut_ptr().cast(), 16, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 0);

        // Differential seek+read sequence check against a reference slice.
        let ops = [
            (0i64, STREAM_SEEK_SET, 123u32),
            (16_380, STREAM_SEEK_SET, 17_000),
            (-500, STREAM_SEEK_CUR, 1024),
            (-100, STREAM_SEEK_END, 256),
        ];
        for stream in [
            assets
                .open("/big.bin", false)
                .unwrap()
                .body
                .unwrap()
                .into_stream(payload.len() as u64),
            Body::Inline(Arc::new(payload.clone())).into_stream(payload.len() as u64),
        ] {
            for (disp, origin, want) in ops {
                let mut pos = 0u64;
                // SAFETY: `stream` is a live COM `IStream` and `pos` is a valid out-pointer.
                unsafe { stream.Seek(disp, origin, Some(&mut pos))? };
                let mut buf = vec![0u8; want as usize];
                let mut got = 0u32;
                // SAFETY: `buf` has `want` writable bytes and `got` is a valid out-pointer.
                let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), want, Some(&mut got)) };
                let expected_end = (pos as usize + want as usize).min(payload.len());
                let expected = &payload[pos as usize..expected_end];
                assert_eq!(got as usize, expected.len());
                assert_eq!(&buf[..got as usize], expected);
                assert_eq!(hr, if got == want { S_OK } else { S_FALSE });
            }
        }

        // Truncated file shorter than its opened length yields a clean short read.
        std::fs::write(&path, b"short")?;
        let truncated = Body::File(Arc::new(std::fs::File::open(&path)?)).into_stream(128);
        let mut short_buf = vec![0x55u8; 32];
        assert_eq!(
            // SAFETY: `short_buf` has 32 writable bytes and `count` is a valid out-pointer.
            unsafe { truncated.Read(short_buf.as_mut_ptr().cast(), 32, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 5);
        assert_eq!(&short_buf[..5], b"short");
        assert_eq!(
            // SAFETY: `short_buf` has 32 writable bytes and `count` is a valid out-pointer.
            unsafe { truncated.Read(short_buf.as_mut_ptr().cast(), 32, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn asset_pool_runs_jobs_survives_panics_and_drains_on_drop() {
        let pool = AssetPool::new(1).unwrap();
        pool.spawn(|| panic!("boom"));
        let (tx, rx) = mpsc::channel();
        for i in 0..4 {
            let tx = tx.clone();
            pool.spawn(move || {
                let _ = tx.send(i);
            });
        }
        drop(tx);
        drop(pool);
        let results: Vec<_> = rx.iter().collect();
        assert_eq!(results, vec![0, 1, 2, 3]);
    }

    #[test]
    fn work_permit_enforces_limit_and_releases_on_drop() {
        static TEST_WORK: AtomicUsize = AtomicUsize::new(0);
        let mut permits = Vec::new();
        while let Some(permit) = WorkPermit::acquire_from(&TEST_WORK, MAX_ASSET_WORK) {
            permits.push(permit);
            assert!(permits.len() <= MAX_ASSET_WORK);
        }
        assert_eq!(permits.len(), MAX_ASSET_WORK);
        assert!(WorkPermit::acquire_from(&TEST_WORK, MAX_ASSET_WORK).is_none());
        permits.pop();
        assert!(WorkPermit::acquire_from(&TEST_WORK, MAX_ASSET_WORK).is_some());
    }
}
