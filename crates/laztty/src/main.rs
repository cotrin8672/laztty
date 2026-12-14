#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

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
mod palette;
#[cfg(windows)]
mod search;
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
mod surface_host;
#[cfg(windows)]
mod test_command;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod webview;
#[cfg(windows)]
mod wheel_curve;
#[cfg(windows)]
mod window_state;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    // Only the authenticated handoff can start a child in the current PTY.
    // It must preserve the shell's environment for that child.
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|arg| arg == "__resume-job").is_some() {
        return match (args.next(), args.next()) {
            (Some(id), None) if session_server::shell_job::run(&id).is_ok() => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        };
    }
    // SAFETY: This is Windows startup, before any worker or logging thread.
    // A GUI started inside a pane must not pass its key to ShellExecuteW.
    unsafe { std::env::remove_var(laztty_core::RESUME_TOKEN_ENV) };
    if args.next_if(|arg| arg == "__surface-host").is_some() {
        return if args.next().is_none() && surface_host::run().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    logging::init();
    if args.next_if(|arg| arg == "__session-server").is_some() {
        let scope = if args.next_if(|arg| arg == "--ssh-share").is_some() {
            session_pipe::Scope::SshShare
        } else {
            session_pipe::Scope::Logon
        };
        if args.next().is_some() {
            return ExitCode::FAILURE;
        }
        return match session_server::run(scope) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                // Direct stderr exit diagnostic captured by callers and session server E2E tests.
                eprintln!("laztty session server: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    if args.next_if(|arg| arg == "__session-bridge").is_some() {
        if args.next().is_some() {
            return ExitCode::FAILURE;
        }
        return match session_bridge::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                // Direct stderr exit diagnostic read by SSH transport (`session_bridge`) and E2E tests.
                eprintln!("laztty session bridge: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    if args.next_if(|arg| arg == "session").is_some() {
        return session_cli::run(args);
    }
    if args.next_if(|arg| arg == "test").is_some() {
        return test_command::run(args);
    }
    launch_window(args)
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
fn run_window(options: options::Options) -> std::process::ExitCode {
    match session_cli::open_default(options) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            host::show_error(&format!("{error:#}"));
            std::process::ExitCode::FAILURE
        }
    }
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
