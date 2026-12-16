/// A representation captured by an explicit paste action.
pub struct ClipboardData {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

pub struct ClipboardFormat<'a> {
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    #[error("clipboard operation is not supported")]
    Unsupported,
    #[error("clipboard is busy")]
    Busy,
    #[error("invalid clipboard data")]
    InvalidData,
    #[error("clipboard I/O error")]
    Io,
}

/// Synchronous operations on the host clipboard. These can run on the PTY
/// parser thread and must never wait for the terminal window thread.
pub trait ClipboardBackend: Send + Sync {
    /// Called after the PTY is opened so the host can check its transport.
    fn supports_kitty(&self) -> bool;
    /// Return false to deliver OSC 52 writes as terminal events, while
    /// still handling Kitty's synchronous multi-format requests here.
    fn handles_osc52_writes(&self) -> bool {
        true
    }
    fn formats(&self) -> Vec<&'static str>;
    fn write(&self, contents: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError>;
}

pub enum ClipboardCommand {
    LegacyWrite,
    LegacyRead,
    Kitty(Option<Vec<u8>>),
}

pub fn password(metadata: &[u8]) -> Option<&[u8]> {
    metadata
        .split(|&byte| byte == b':')
        .find_map(|field| field.strip_prefix(b"pw="))
        .filter(|value| (1..=128).contains(&value.len()))
}
