//! Local HTML page mapping, viewport placement geometry, and focus events.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, ensure};
use url::{Origin, Url};
use windows::Win32::Foundation::RECT;

#[derive(Clone, Debug)]
pub(crate) struct Page {
    pub(super) directory: PathBuf,
    pub(super) entry: PathBuf,
}

impl Page {
    pub(crate) fn new(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path)
            .with_context(|| format!("resolve WebView2 HTML file {}", path.display()))?;
        let directory = path.parent().context("HTML file has no parent directory")?;
        Self::from_directory(directory, &path)
    }

    pub(crate) fn from_directory(directory: &Path, path: &Path) -> Result<Self> {
        ensure!(
            path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
            }),
            "WebView2 requires a local .html or .htm file: {}",
            path.display()
        );
        let metadata = path
            .metadata()
            .with_context(|| format!("open WebView2 HTML file {}", path.display()))?;
        ensure!(
            metadata.is_file(),
            "expected an HTML file: {}",
            path.display()
        );
        let entry = path
            .strip_prefix(directory)
            .context("HTML entry is outside the mapped directory")?;
        Ok(Self {
            // Extended Windows paths do not normalize separators in nested WebView2 asset URLs.
            directory: dunce::simplified(directory).to_path_buf(),
            entry: entry.to_path_buf(),
        })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(super) fn url(&self, host: &str) -> Result<Url> {
        let mut url = Url::parse(&format!("https://{host}/"))?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow!("invalid WebView2 asset origin"))?;
            for component in self.entry.components() {
                let std::path::Component::Normal(segment) = component else {
                    anyhow::bail!("HTML entry must be inside the mapped directory");
                };
                segments.push(
                    segment
                        .to_str()
                        .context("HTML entry must be valid Unicode")?,
                );
            }
        }
        Ok(url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// The entire viewport, in physical pixels relative to the terminal HWND.
    pub bounds: RECT,
    /// The visible part of the viewport, in physical pixels relative to the visual.
    pub clip: RECT,
}

impl Placement {
    pub(super) fn has_visible_area(self) -> bool {
        self.clip.left < self.clip.right && self.clip.top < self.clip.bottom
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FocusEvent {
    GotFocus,
    LostFocus,
    MoveFocusRequested,
}

pub(super) fn allows_local_page(uri: &str, origin: &Origin) -> bool {
    Url::parse(uri).is_ok_and(|url| url.scheme() == "https" && url.origin() == *origin)
}
