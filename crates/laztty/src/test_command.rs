use crate::{attach_cli, options::Options, run_window};
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use laztty_surface::{ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV};
use std::{
    io,
    path::PathBuf,
    process::{Command, ExitCode},
};
use windows_sys::Win32::{
    Foundation::ERROR_ACCESS_DENIED,
    System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum DemoMode {
    #[default]
    All,
    Webview,
    Kgp,
}

#[derive(Debug, Parser)]
#[command(
    name = "laztty test",
    about = "Try WebView2 and Kitty Graphics in laztty."
)]
struct Args {
    /// Feature to try.
    #[arg(value_enum, default_value = "all")]
    mode: DemoMode,
    /// Run the demo in the current laztty pane.
    #[arg(long)]
    here: bool,
}

pub(super) fn run(args: impl Iterator<Item = String>) -> ExitCode {
    let args = match Args::try_parse_from(std::iter::once("laztty test".into()).chain(args)) {
        Ok(args) => args,
        Err(error) => {
            attach_cli(if error.use_stderr() {
                STD_ERROR_HANDLE
            } else {
                STD_OUTPUT_HANDLE
            });
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() { 2 } else { 0 });
        }
    };
    match launch(args) {
        Ok(Some(options)) => run_window(options),
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            attach_cli(STD_ERROR_HANDLE);
            // Direct user-facing CLI subcommand exit error.
            eprintln!("laztty test: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn launch(args: Args) -> Result<Option<Options>> {
    let executable = std::env::current_exe()?.with_file_name("laztty-view.exe");
    ensure!(
        executable.is_file(),
        "laztty-view.exe is missing from the laztty folder"
    );
    let mode = args
        .mode
        .to_possible_value()
        .expect("every demo has a CLI value");
    if args.here {
        launch_here(executable, mode.get_name())?;
        return Ok(None);
    }
    let executable = executable
        .to_str()
        .context("laztty path is not valid Unicode")?;
    let mut options = Options::parse(
        [
            "--no-config",
            "--font",
            "Consolas",
            "--",
            executable,
            "--test-demo",
            mode.get_name(),
        ]
        .into_iter()
        .map(str::to_owned),
    )?
    .context("create the demo window settings")?;
    options.initial_grid = (72, 22);
    Ok(Some(options))
}

fn launch_here(executable: PathBuf, mode: &str) -> Result<()> {
    ensure!(
        [ORZMA_SOCK_ENV, ORZMA_TOKEN_ENV]
            .iter()
            .all(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty())),
        "run with --here from inside a laztty pane"
    );
    // SAFETY: Attach the GUI application to its parent's console so the
    // console-subsystem worker inherits that console.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
            return Err(error).context("attach to the laztty pane");
        }
    }
    Command::new(executable)
        .args(["--test-demo", mode, "--here"])
        .spawn()
        .context("start the pane demo")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_individual_and_current_pane_modes() {
        let defaults = Args::try_parse_from(["laztty test"]).unwrap();
        assert_eq!(defaults.mode, DemoMode::All);
        assert!(!defaults.here);
        let webview = Args::try_parse_from(["laztty test", "webview"]).unwrap();
        assert_eq!(webview.mode, DemoMode::Webview);
        let kgp = Args::try_parse_from(["laztty test", "--here", "kgp"]).unwrap();
        assert_eq!(kgp.mode, DemoMode::Kgp);
        assert!(kgp.here);
        assert!(Args::try_parse_from(["laztty test", "other"]).is_err());
    }
}
