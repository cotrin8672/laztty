mod stream;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use super::{Inbox, NativePageEvent, ProtocolPage};
use cap_std::fs::Dir;
use laztty_surface::WebviewAsset;
use percent_encoding::percent_decode_str;
use url::Url;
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
    ssh: bool,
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
    fn status_code(&self) -> u16 {
        match self {
            Self::Forbidden => 403,
            Self::Missing => 404,
            Self::TooLarge => 413,
        }
    }
}

impl AssetSource {
    /// Called on the server's bounded asset worker pool. Never interpret the
    /// requested URL as a client path, even for a same-machine attachment.
    pub(crate) fn read_asset(
        &self,
        url: &str,
        handle: &str,
    ) -> std::result::Result<(String, Vec<u8>), u16> {
        let url = Url::parse(url).map_err(|_| 400u16)?;
        if !super::matches_registration(&url, handle) {
            return Err(403);
        }
        let asset = self.open(url.path(), false).map_err(|e| e.status_code())?;
        if asset.length > MAX_ASSET_BYTES {
            return Err(413);
        }
        let bytes = match asset.body {
            Some(Body::Inline(bytes)) => (*bytes).clone(),
            Some(Body::File(file)) => {
                let mut bytes = Vec::with_capacity(asset.length as usize);
                (&*file)
                    .take(asset.length)
                    .read_to_end(&mut bytes)
                    .map_err(|_| 500u16)?;
                if bytes.len() as u64 != asset.length {
                    return Err(500);
                }
                bytes
            }
            None => return Err(500),
        };
        Ok((asset.content_type, bytes))
    }

    fn open(&self, path: &str, head: bool) -> std::result::Result<Asset, AssetError> {
        let path = relative_path(path)?;
        match self {
            Self::Inline(html) if path == Path::new("index.html") => Ok(Asset {
                content_type: "text/html; charset=utf-8".into(),
                length: html.len() as u64,
                ssh: false,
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
                    ssh: false,
                    body: (!head).then(|| Body::File(Arc::new(file.into_std()))),
                })
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ResourceResponses {
    pending: RefCell<HashMap<u64, PendingResponse>>,
}

impl ProtocolPage {
    pub(super) fn request_asset(
        &self,
        args: ICoreWebView2WebResourceRequestedEventArgs,
        environment: &ICoreWebView2Environment,
        method: &str,
        url: String,
        inbox: &Inbox,
    ) -> Result<()> {
        let reject = |status| respond(&args, environment, status, None);
        let head = match method {
            "GET" => false,
            "HEAD" => true,
            _ => return reject((405, "Method Not Allowed")),
        };
        if !Url::parse(&url).is_ok_and(|uri| uri.scheme() == "orzma" && self.site.allows(&uri)) {
            return reject((403, "Forbidden"));
        }
        let bytes = url.len();
        if self.resources.pending.borrow().len() >= MAX_PAGE_REQUESTS || !self.has_room(bytes) {
            return reject((503, "Service Unavailable"));
        }
        // Each request has one COM deferral owned solely by the UI thread.
        // Never reuse an ID when a controller for this mount is replaced.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let request = NEXT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: args is the live event on this STA, before the handler returns.
        let deferral = Deferral(unsafe { args.GetDeferral()? });
        self.resources.pending.borrow_mut().insert(
            request,
            PendingResponse {
                head,
                args,
                environment: environment.clone(),
                _deferral: deferral,
            },
        );
        self.post(NativePageEvent::Asset { request, url }, bytes, inbox);
        Ok(())
    }

    pub(in crate::webview) fn asset_reply(
        &self,
        request: u64,
        mime: String,
        bytes: Vec<u8>,
        status: u16,
    ) {
        let pending = self.resources.pending.borrow_mut().remove(&request);
        let Some(pending) = pending else {
            return;
        };
        let response = remote_asset(status, mime, bytes, pending.head, self.ssh);
        let result = match response {
            Ok(asset) => respond(
                &pending.args,
                &pending.environment,
                (200, "OK"),
                Some(asset),
            ),
            Err(status) => respond(&pending.args, &pending.environment, status, None),
        };
        if let Err(error) = result {
            tracing::warn!("respond to WebView2 asset request: {error}");
        }
    }

    pub(in crate::webview) fn cancel_resources(&self) {
        let pending = self.resources.pending.take();
        drop(pending);
    }
}

fn remote_asset(
    status: u16,
    mime: String,
    bytes: Vec<u8>,
    head: bool,
    ssh: bool,
) -> std::result::Result<Asset, (i32, &'static str)> {
    if status != 200 {
        return Err(match status {
            403 => (403, "Forbidden"),
            404 => (404, "Not Found"),
            413 => (413, "Content Too Large"),
            503 => (503, "Service Unavailable"),
            _ => (502, "Bad Gateway"),
        });
    }
    if bytes.len() as u64 > MAX_ASSET_BYTES
        || mime.is_empty()
        || mime.len() > 256
        || !mime.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
    {
        return Err((502, "Bad Gateway"));
    }
    Ok(Asset {
        content_type: mime,
        length: bytes.len() as u64,
        body: (!head).then(|| Body::Inline(Arc::new(bytes))),
        ssh,
    })
}

struct PendingResponse {
    head: bool,
    _deferral: Deferral,
    args: ICoreWebView2WebResourceRequestedEventArgs,
    environment: ICoreWebView2Environment,
}

pub(crate) fn queue_asset_work(job: impl FnOnce() + Send + 'static) -> bool {
    static POOL: OnceLock<Option<AssetPool>> = OnceLock::new();
    let Some(permit) = WorkPermit::acquire() else {
        return false;
    };
    let Some(pool) = POOL.get_or_init(|| {
        AssetPool::new(ASSET_WORKERS)
            .map_err(|error| tracing::warn!("start WebView asset workers: {error}"))
            .ok()
    }) else {
        return false;
    };
    pool.spawn(move || {
        let _permit = permit;
        job();
    });
    true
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

fn respond(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    environment: &ICoreWebView2Environment,
    (status, reason): (i32, &str),
    asset: Option<Asset>,
) -> Result<()> {
    let policy = if asset.as_ref().is_some_and(|a| a.ssh) {
        "\r\nContent-Security-Policy: default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; worker-src 'none'; frame-src 'none'\r\nX-DNS-Prefetch-Control: off"
    } else {
        ""
    };
    let (content_type, length, stream) = match asset {
        Some(Asset {
            content_type,
            length,
            body,
            ..
        }) => (
            content_type,
            length,
            body.map(|body| body.into_stream(length)),
        ),
        None => ("text/plain".into(), 0, None),
    };
    let headers = HSTRING::from(format!(
        "Content-Type: {content_type}\r\nContent-Length: {length}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store{policy}"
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
    use std::{io::Write, sync::mpsc};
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
    fn registered_assets_stay_with_the_server_handle_and_preserve_response_length()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("style #1.css"), b"a{}")?;
        let source =
            AssetSource::Directory(Dir::open_ambient_dir(root.path(), ambient_authority())?);
        let url = "orzma://demo/style%20%231.css?v=2";
        assert_eq!(source.read_asset(url, "other"), Err(403));
        assert_eq!(source.read_asset("file:///style.css", "demo"), Err(403));
        assert_eq!(source.read_asset("orzma://demo/missing", "demo"), Err(404));
        let (mime, bytes) = source.read_asset(url, "demo").unwrap();
        assert_eq!(mime, "text/css");
        assert_eq!(&bytes, b"a{}");
        let head = remote_asset(200, mime, bytes, true, true).unwrap();
        assert_eq!(head.length, 3);
        assert!(head.body.is_none() && head.ssh);
        std::fs::write(root.path().join("style #1.css"), b"body{}")?;
        assert_eq!(source.read_asset(url, "demo").unwrap().1, b"body{}");
        Ok(())
    }

    #[test]
    fn remote_metadata_cannot_add_headers_or_issue_redirects() {
        for mime in ["", "text/html\r\nSet-Cookie: forged", "text/css\0"] {
            assert!(matches!(
                remote_asset(200, mime.into(), vec![], false, true),
                Err((502, _))
            ));
        }
        assert!(matches!(
            remote_asset(302, "text/html".into(), vec![], false, true),
            Err((502, _))
        ));
        assert!(matches!(
            remote_asset(503, String::new(), vec![], false, true),
            Err((503, _))
        ));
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
        let payload: Vec<u8> = (0..40_000)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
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
