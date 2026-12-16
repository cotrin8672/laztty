//! Shared Windows local IPC transport primitives: security descriptors and named pipes.

#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod security;
