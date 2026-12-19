use std::{io, sync::OnceLock};
use tokio::runtime::{Builder, Runtime};

/// Session pipes and surface sockets share one I/O and timer driver.
/// Keep synchronous pipe operations on session threads, not runtime workers.
pub fn shared_runtime() -> io::Result<&'static Runtime> {
    static RUNTIME: OnceLock<io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("laztty-ipc")
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|error| io::Error::new(error.kind(), error.to_string()))
}
