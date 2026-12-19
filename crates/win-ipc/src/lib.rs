//! Windows local IPC runtime, security descriptors and named pipes.

pub mod package;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
mod runtime;
#[cfg(windows)]
pub mod security;

#[cfg(windows)]
pub use laztty_win_argv::resume_command_line;
#[cfg(windows)]
pub use runtime::shared_runtime;
