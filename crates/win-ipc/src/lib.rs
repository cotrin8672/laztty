//! Windows local IPC runtime, security descriptors and named pipes.

#[cfg(windows)]
pub mod job;
pub mod package;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
mod runtime;
#[cfg(windows)]
pub mod security;
#[cfg(any(windows, test))]
mod storage_policy;

#[cfg(windows)]
pub use laztty_win_argv::resume_command_line;
#[cfg(windows)]
pub use runtime::shared_runtime;
