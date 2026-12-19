//! Shared registration policy and response data, without a WebView2 or
//! server dependency. File handles are local; only bytes travel over the wire.
#[cfg(feature = "server")]
use std::fs::File;
use std::sync::Arc;
use url::Url;

pub(crate) const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn matches_registration(url: &Url, handle: &str) -> bool {
    url.scheme() == "orzma"
        && url.host_str() == Some(handle)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}

#[derive(Clone)]
pub(crate) enum Body {
    #[cfg(feature = "server")]
    File(Arc<File>),
    Inline(Arc<Vec<u8>>),
}

pub(crate) struct Asset {
    pub(crate) content_type: String,
    pub(crate) length: u64,
    pub(crate) body: Option<Body>,
    #[cfg(feature = "client")]
    pub(crate) ssh: bool,
}
