//! Copies the only document a page can request off the session thread.
use crate::page_asset::MAX_ASSET_BYTES;
use laztty_core::ApcDocument;
use std::{
    io,
    sync::{Arc, OnceLock},
};

const ASSET_WORKERS: usize = 4;
const MAX_ASSET_WORK: usize = 256;

pub(super) fn read_document(document: &ApcDocument) -> Result<(String, Vec<u8>), u16> {
    let bytes = document.text().as_bytes();
    if bytes.len() as u64 > MAX_ASSET_BYTES {
        return Err(413);
    }
    let mime = if document.svg() {
        "image/svg+xml; charset=utf-8"
    } else {
        "text/html; charset=utf-8"
    };
    Ok((mime.into(), bytes.to_vec()))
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
    use std::sync::mpsc;

    #[test]
    fn offline_documents_preserve_bytes_and_type() {
        for (svg, text, mime) in [
            (false, "<p>日本語</p>", "text/html; charset=utf-8"),
            (true, "<svg/>", "image/svg+xml; charset=utf-8"),
        ] {
            let doc = ApcDocument::new(text.into(), svg).unwrap();
            assert_eq!(
                read_document(&doc),
                Ok((mime.into(), text.as_bytes().to_vec()))
            );
        }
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
