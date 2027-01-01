#[cfg(windows)]
mod app_dir;
#[cfg(windows)]
mod cell_row;
#[cfg(all(windows, feature = "client"))]
mod chrome;
#[cfg(all(windows, feature = "client"))]
mod cli_console;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod color;
#[cfg(all(windows, feature = "client"))]
mod config;
#[cfg(all(windows, feature = "client"))]
mod display_command;
#[cfg(all(windows, feature = "client"))]
mod dnd;
#[cfg(all(windows, feature = "client"))]
mod entry;
#[cfg(all(windows, feature = "client"))]
mod gui;
#[cfg(all(windows, feature = "client"))]
mod host;
#[cfg(all(windows, feature = "client"))]
mod input_state;
#[cfg(all(windows, feature = "client"))]
mod keyboard;
#[cfg(windows)]
mod logging;
#[cfg(all(windows, feature = "client"))]
mod options;
#[cfg(all(windows, feature = "server"))]
mod output_wake;
#[cfg(windows)]
mod page_asset;
#[cfg(all(windows, feature = "client"))]
mod palette;
#[cfg(windows)]
mod persistence;
#[cfg(all(test, not(windows)))]
#[path = "keyboard/replay.rs"]
mod replay;
#[cfg(all(windows, feature = "server"))]
use std::sync as output_sync;
#[cfg(all(windows, feature = "client"))]
mod remote_display;
#[cfg(all(windows, feature = "client"))]
mod resume_job;
#[cfg(all(windows, feature = "client"))]
mod session_bridge;
#[cfg(all(windows, feature = "client"))]
mod session_cli;
#[cfg(all(windows, feature = "client"))]
mod session_client;
#[cfg(windows)]
mod session_frame;
#[cfg(windows)]
mod session_pipe;
#[cfg(windows)]
mod session_quic;
#[cfg(all(windows, feature = "server"))]
mod session_server;
#[cfg(all(windows, feature = "server"))]
mod session_transitions;
#[cfg(all(windows, feature = "client"))]
mod session_window;
#[cfg(windows)]
mod session_wire;
#[cfg(all(windows, feature = "client"))]
mod status_line;
#[cfg(windows)]
mod terminal_input;
#[cfg(all(windows, feature = "client"))]
mod test_command;
#[cfg(all(windows, feature = "client"))]
mod watch;
#[cfg(all(windows, feature = "client"))]
mod webview;
#[cfg(all(windows, feature = "client"))]
mod wheel_curve;
#[cfg(all(windows, feature = "client"))]
mod window_state;

#[cfg(windows)]
fn lock_or_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(windows)]
fn initialize() {
    // SAFETY: Startup is still single-threaded. A GUI opened from a pane must not
    // leak the shell's resume token; only the authorized hook retains it.
    unsafe { std::env::remove_var(laztty_terminal_api::RESUME_TOKEN_ENV) };
    logging::init();
}

#[cfg(feature = "client")]
pub mod client {
    #[cfg(windows)]
    pub fn main() -> std::process::ExitCode {
        use super::*;
        use entry::Entry;
        use std::process::ExitCode;

        let mut args = std::env::args().skip(1).peekable();
        let entry = Entry::take(&mut args);
        // Only the authenticated handoff may preserve the shell environment.
        if entry != Entry::ResumeJob {
            initialize();
        }
        // Window entries verify on the connection worker while the GUI initializes.
        if !matches!(entry, Entry::Server | Entry::Window | Entry::SessionWindow)
            && let Err(err) = session_pipe::verify_runtime()
        {
            return report_service_result("runtime", Err(err));
        }
        match entry {
            Entry::Window => launch_window(args),
            Entry::Session => session_cli::run(args),
            Entry::SessionWindow => session_cli::launch::child(args),
            Entry::Test => test_command::run(args),
            Entry::Display => display_command::run(args),
            #[cfg(feature = "server")]
            Entry::Server => run_server(args),
            #[cfg(not(feature = "server"))]
            Entry::Server => ExitCode::FAILURE,
            Entry::Bridge if args.next().is_none() => {
                report_service_result("bridge", session_bridge::run())
            }
            Entry::Bridge => ExitCode::FAILURE,
            Entry::ResumeJob => match (args.next(), args.next()) {
                (Some(id), None) if resume_job::run(&id).is_ok() => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            },
        }
    }

    #[cfg(not(windows))]
    pub fn main() -> std::process::ExitCode {
        // Direct user-facing CLI error on unsupported platforms (tracing is Windows-only here).
        eprintln!("laztty requires a Windows desktop session.");
        std::process::ExitCode::FAILURE
    }
}

#[cfg(feature = "server-bin")]
pub mod server {
    pub fn main() -> std::process::ExitCode {
        #[cfg(windows)]
        {
            let mut args = std::env::args().skip(1);
            if args.next().as_deref() == Some(super::session_pipe::SERVER_SUBCOMMAND) {
                super::initialize();
                return super::run_server(args);
            }
        }
        std::process::ExitCode::FAILURE
    }
}

#[cfg(all(windows, feature = "client"))]
fn launch_window(args: impl Iterator<Item = String>) -> std::process::ExitCode {
    use std::process::ExitCode;
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    let options = match options::Options::parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            attach_cli(STD_OUTPUT_HANDLE);
            print!("{}", options::help());
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let message = format!("{error:#}\nRun laztty --help for usage.");
            if attach_cli(STD_ERROR_HANDLE) {
                // Direct user-facing CLI argument parse error when attached to a console.
                eprintln!("laztty: {message}");
            } else {
                host::show_error(&message);
            }
            return ExitCode::from(2);
        }
    };
    run_window(options)
}

#[cfg(all(windows, feature = "server"))]
fn run_server(args: impl Iterator<Item = String>) -> std::process::ExitCode {
    let mut args = args.peekable();
    let detached = args
        .next_if(|arg| arg == session_pipe::SERVER_DETACHED_FLAG)
        .is_some();
    let scope = match (args.next().as_deref(), args.next()) {
        (None, None) => session_pipe::Scope::Logon,
        (Some(session_pipe::SERVER_SSH_SHARE_FLAG), None) => session_pipe::Scope::SshShare,
        _ => return std::process::ExitCode::FAILURE,
    };
    if detached && let Err(error) = session_pipe::check_detached_job() {
        eprintln!("laztty session server: {error:#}");
        return std::process::ExitCode::from(session_pipe::UNSUITABLE_JOB_EXIT);
    }
    report_service_result(
        "server",
        session_pipe::verify_runtime().and_then(|()| session_server::run(scope)),
    )
}

#[cfg(windows)]
fn report_service_result(name: &str, result: anyhow::Result<()>) -> std::process::ExitCode {
    if let Err(error) = result {
        // stdout is reserved for the SSH session transport.
        eprintln!("laztty session {name}: {error:#}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(all(windows, feature = "client"))]
fn run_window(options: options::Options) -> std::process::ExitCode {
    if let Some(mut launch) = interactive_window_command() {
        return match launch.args(std::env::args_os().skip(1)).spawn() {
            Ok(_) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                // Direct CLI diagnostic for a failed window launch.
                eprintln!("laztty: start window: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match session_cli::open_default(options) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            host::show_error(&format!("{error:#}"));
            std::process::ExitCode::FAILURE
        }
    }
}

// Keep the shell prompt available when opening a window interactively.
// Redirected callers may track the window PID and wait for its exit.
#[cfg(all(windows, feature = "client"))]
fn interactive_window_command() -> Option<std::process::Command> {
    use std::{
        io::{self, IsTerminal},
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::System::{
        Console::{FreeConsole, GetConsoleProcessList},
        Threading::DETACHED_PROCESS,
    };

    // SAFETY: The process list buffer has one writable entry. A larger return
    // value means that our console is shared with another process.
    let count = unsafe { GetConsoleProcessList(&mut 0, 1) };
    if count <= 1 || !io::stdout().is_terminal() {
        if count != 0 {
            // SAFETY: This GUI will not use its console. Detach only our process.
            unsafe { FreeConsole() };
        }
        return None;
    }
    // The window process verifies the runtime itself. Do not hash it here as well.
    let mut launch = Command::new(std::env::current_exe().ok()?);
    // The long-lived child uses its own stdio. In particular, retaining an
    // inherited copy of PowerShell's stderr pipe keeps a redirected command
    // waiting for EOF even after this launcher has exited.
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
        System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE},
    };
    for stream in [STD_INPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: These are borrowed process handles. This changes only their
        // inheritance flag in this short-lived launcher and never closes them.
        unsafe {
            let handle = GetStdHandle(stream);
            if GetFileType(handle) == FILE_TYPE_PIPE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
    launch
        .creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Some(launch)
}

#[cfg(all(windows, feature = "client"))]
fn attach_cli(stream: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle},
    };
    // SAFETY: Standard Win32 console attachment/handle queries with no pointer arguments.
    unsafe {
        let has_stream = || {
            let handle = GetStdHandle(stream);
            !handle.is_null() && handle != INVALID_HANDLE_VALUE
        };
        has_stream() || (AttachConsole(ATTACH_PARENT_PROCESS) != 0 && has_stream())
    }
}
