//! Shared Windows local IPC transport primitives: security descriptors, named pipes, and framing.

pub mod framing;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod security;
