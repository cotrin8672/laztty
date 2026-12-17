#[cfg(windows)]
mod cell_row;
#[cfg(windows)]
mod chrome;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod config;
#[cfg(windows)]
mod dnd;
#[cfg(windows)]
mod entry;
#[cfg(windows)]
mod gui;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod input_state;
#[cfg(windows)]
mod keyboard;
#[cfg(windows)]
mod logging;
#[cfg(windows)]
mod options;
#[cfg(windows)]
mod output_wake;
#[cfg(windows)]
mod page_asset;
#[cfg(windows)]
mod palette;
#[cfg(windows)]
mod persistence;
#[cfg(windows)]
use std::sync as output_sync;
#[cfg(windows)]
mod resume_job;
#[cfg(windows)]
mod session_bridge;
#[cfg(windows)]
mod session_cli;
#[cfg(windows)]
mod session_client;
#[cfg(windows)]
mod session_frame;
#[cfg(windows)]
mod session_pipe;
#[cfg(windows)]
mod session_server;
#[cfg(windows)]
mod session_window;
#[cfg(windows)]
mod session_wire;
#[cfg(windows)]
mod status_line;
#[cfg(windows)]
mod terminal_input;
#[cfg(windows)]
mod test_command;
#[cfg(windows)]
mod view_cli;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod webview;
#[cfg(windows)]
mod wheel_curve;
#[cfg(windows)]
mod window_state;

#[cfg(windows)]
fn lock_or_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use entry::Entry;
    use std::process::ExitCode;

    let mut args = std::env::args().skip(1).peekable();
    let entry = Entry::take(&mut args);
    // Only the authenticated handoff may preserve the shell environment.
    if entry != Entry::ResumeJob {
        // SAFETY: This is Windows startup, before any worker or logging thread.
        // A GUI started inside a pane must not pass its key to ShellExecuteW.
        unsafe { std::env::remove_var(laztty_terminal_api::RESUME_TOKEN_ENV) };
        logging::init();
    }
    match entry {
        Entry::Window => launch_window(args),
        Entry::Session => session_cli::run(args),
        Entry::SessionWindow => session_cli::launch::child(args),
        Entry::View => view_cli::run(args),
        Entry::Test => test_command::run(args),
        Entry::Server => run_server(args),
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

#[cfg(windows)]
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

#[cfg(windows)]
fn run_server(mut args: impl Iterator<Item = String>) -> std::process::ExitCode {
    let scope = match (args.next().as_deref(), args.next()) {
        (None, None) => session_pipe::Scope::Logon,
        (Some("--ssh-share"), None) => session_pipe::Scope::SshShare,
        _ => return std::process::ExitCode::FAILURE,
    };
    report_service_result("server", session_server::run(scope))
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

#[cfg(windows)]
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
#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    // Direct user-facing CLI error on unsupported platforms (tracing is Windows-only here).
    eprintln!("laztty requires a Windows desktop session.");
    std::process::ExitCode::FAILURE
}
