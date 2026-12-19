//! The server retains the registration's directory handle and reads assets
//! off the session thread. Attached windows only receive the response bytes.
use crate::page_asset::{Asset, Body, MAX_ASSET_BYTES, matches_registration};
use cap_std::fs::Dir;
use laztty_surface::WebviewAsset;
use percent_encoding::percent_decode_str;
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use url::Url;

const ASSET_WORKERS: usize = 4;
const MAX_ASSET_WORK: usize = 256;

pub(super) enum AssetSource {
    Directory(Dir),
    Inline(Arc<Vec<u8>>),
    Apc(Arc<laztty_core::ApcDocument>),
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
    pub(super) fn read_asset(
        &self,
        url: &str,
        handle: &str,
    ) -> std::result::Result<(String, Vec<u8>), u16> {
        let url = Url::parse(url).map_err(|_| 400u16)?;
        if !matches_registration(&url, handle) {
            return Err(403);
        }
        if matches!(self, Self::Apc(document) if url.as_str() != super::apc::document_url(handle, document.svg()))
        {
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
                #[cfg(feature = "client")]
                ssh: false,
                body: (!head).then(|| Body::Inline(html.clone())),
            }),
            Self::Inline(_) => Err(AssetError::Missing),
            Self::Apc(document) if url_path_for_apc(path.as_path(), document.svg()) => Ok(Asset {
                content_type: if document.svg() {
                    "image/svg+xml; charset=utf-8".into()
                } else {
                    "text/html; charset=utf-8".into()
                },
                length: document.text().len() as u64,
                #[cfg(feature = "client")]
                ssh: false,
                body: (!head).then(|| Body::Inline(Arc::new(document.text().as_bytes().to_vec()))),
            }),
            Self::Apc(_) => Err(AssetError::Missing),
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
                    #[cfg(feature = "client")]
                    ssh: false,
                    body: (!head).then(|| Body::File(Arc::new(file.into_std()))),
                })
            }
        }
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

pub(super) fn queue_asset_work(job: impl FnOnce() + Send + 'static) -> bool {
    static POOL: OnceLock<Option<AssetPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        AssetPool::new(ASSET_WORKERS, MAX_ASSET_WORK)
            .map_err(|error| tracing::warn!("start WebView asset workers: {error}"))
            .ok()
    })
    .as_ref()
    .is_some_and(|pool| pool.try_spawn(job))
}

struct AssetPool {
    runtime: tokio::runtime::Runtime,
    permits: Arc<tokio::sync::Semaphore>,
}

impl AssetPool {
    fn new(num_threads: usize, max_work: usize) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(num_threads)
            .thread_name("webview-assets")
            .build()?;
        Ok(Self {
            runtime,
            permits: Arc::new(tokio::sync::Semaphore::new(max_work)),
        })
    }

    fn try_spawn(&self, job: impl FnOnce() + Send + 'static) -> bool {
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            return false;
        };
        self.runtime.spawn_blocking(move || {
            let _permit = permit;
            job();
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::sync::mpsc;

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
    fn apc_serves_only_the_exact_registered_document() {
        let id = "0123456789abcdef0123456789abcdef";
        for (svg, text, mime) in [
            (false, "<p>offline</p>", "text/html; charset=utf-8"),
            (true, "<svg/>", "image/svg+xml; charset=utf-8"),
        ] {
            let source = AssetSource::Apc(Arc::new(
                laztty_core::ApcDocument::new(text.into(), svg).unwrap(),
            ));
            let document = super::super::apc::document_url(id, svg);
            assert_eq!(
                source.read_asset(&document, id),
                Ok((mime.into(), text.as_bytes().to_vec()))
            );
            for url in [
                format!("{document}?other"),
                format!("{document}#other"),
                format!("orzma://{id}/other.html"),
                "https://example.invalid/index.html".into(),
            ] {
                assert_eq!(source.read_asset(&url, id), Err(403), "{url}");
            }
            assert_eq!(source.read_asset(&document, "different"), Err(403));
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
    fn registered_assets_stay_with_the_server_handle_and_reread_files() -> anyhow::Result<()> {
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
        std::fs::write(root.path().join("style #1.css"), b"body{}")?;
        assert_eq!(source.read_asset(url, "demo").unwrap().1, b"body{}");
        Ok(())
    }

    #[cfg(windows)]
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
    fn head_only_reports_length_without_a_body() -> anyhow::Result<()> {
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
        assert!(matches!(get.body, Some(Body::File(_))));
        Ok(())
    }

    #[test]
    fn asset_pool_runs_jobs_survives_panics_and_drains_on_drop() {
        let pool = AssetPool::new(1, MAX_ASSET_WORK).unwrap();
        assert!(pool.try_spawn(|| panic!("boom")));
        let (tx, rx) = mpsc::channel();
        for i in 0..4 {
            let tx = tx.clone();
            assert!(pool.try_spawn(move || {
                let _ = tx.send(i);
            }));
        }
        drop(tx);
        drop(pool);
        let results: Vec<_> = rx.iter().collect();
        assert_eq!(results, vec![0, 1, 2, 3]);
    }

    #[test]
    fn asset_pool_enforces_work_limit_and_releases_permits() {
        let pool = AssetPool::new(1, 1).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        assert!(pool.try_spawn(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        }));
        started_rx.recv().unwrap();
        assert!(!pool.try_spawn(|| {}));
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !pool.try_spawn(|| {}) {
            assert!(
                std::time::Instant::now() < deadline,
                "permit was not released"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

fn url_path_for_apc(path: &Path, svg: bool) -> bool {
    path == Path::new(if svg { "index.svg" } else { "index.html" })
}
