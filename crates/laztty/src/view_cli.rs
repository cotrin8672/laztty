//! A form is an ordinary Orzma registration. Only its first submit goes to stdout.
mod client;
mod console;

use anyhow::{Context, Result, ensure};
use clap::{Parser, value_parser};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
};

pub(crate) use client::WebView;
pub(crate) use console::{open_console, write_console_vt};

#[derive(Parser)]
#[command(
    name = "laztty view",
    about = "Open a local HTML form in this pane and print its first submit as one JSON line.",
    after_help = "Submit from the page with window.orzma.emit(\"submit\", value)."
)]
struct Args {
    /// Width in terminal columns (1-400).
    #[arg(long, value_name = "N", default_value_t = 40, value_parser = value_parser!(u16).range(1..=400))]
    cols: u16,
    /// Height in terminal rows (1-200).
    #[arg(long, value_name = "N", default_value_t = 8, value_parser = value_parser!(u16).range(1..=200))]
    rows: u16,
    /// Local HTML file. Relative assets are served from its directory.
    #[arg(value_name = "FILE")]
    html: PathBuf,
}

pub(super) fn run(args: impl Iterator<Item = String>) -> ExitCode {
    let args = match Args::try_parse_from(std::iter::once("laztty view".into()).chain(args)) {
        Ok(args) => args,
        Err(error) => {
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() { 2 } else { 0 });
        }
    };
    match submit(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Direct CLI diagnostic. Successful JSON is the only stdout output.
            eprintln!("laztty view: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn submit(args: Args) -> Result<()> {
    let path = std::path::absolute(&args.html).context("resolve HTML file path")?;
    ensure!(path.is_file(), "HTML file not found: {}", path.display());
    let console = open_console()?;
    let mut view = WebView::file(&path)?;
    crate::logging::webview_bootstrap(&view.instance, "cli_registered");
    write_console_vt(&console, &placement(&view.instance, args.rows, args.cols))?;
    crate::logging::webview_bootstrap(&view.instance, "cli_apc_written");
    loop {
        let (event, payload) = view.next_event()?;
        if event == "submit" {
            drop(view);
            write_answer(payload)?;
            return Ok(());
        }
    }
}

fn write_answer(payload: serde_json::Value) -> io::Result<()> {
    use windows_sys::Win32::System::Console::GetConsoleOutputCP;

    let mut out = io::stdout().lock();
    // PowerShell decodes native pipelines using the console code page. ASCII
    // JSON escapes preserve Unicode on legacy code pages without changing them.
    // SAFETY: This only reads the current console's output code page.
    if out.is_terminal() || unsafe { GetConsoleOutputCP() } == 65001 {
        return writeln!(out, "{payload}");
    }
    for unit in payload.to_string().encode_utf16() {
        if unit <= 0x7f {
            out.write_all(&[unit as u8])?;
        } else {
            write!(out, "\\u{unit:04x}")?;
        }
    }
    writeln!(out)
}

fn placement(instance: &str, rows: u16, cols: u16) -> String {
    let lines = "\r\n".repeat(usize::from(rows));
    format!("\r\n\x1b_Omount;n={instance},r={rows},c={cols}\x1b\\{lines}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_reserves_rows_after_the_cursor_and_uses_the_apc_bounds() {
        let args = Args::try_parse_from(["view", "index.html"]).unwrap();
        assert_eq!(
            placement("0123456789abcdef0123456789abcdef", args.rows, args.cols),
            "\r\n\x1b_Omount;n=0123456789abcdef0123456789abcdef,r=8,c=40\x1b\\\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n"
        );
        for (rows, cols) in [("1", "1"), ("200", "400")] {
            assert!(
                Args::try_parse_from(["view", "--rows", rows, "--cols", cols, "form.html"]).is_ok()
            );
        }
        for (rows, cols) in [("0", "1"), ("1", "0"), ("201", "1"), ("1", "401")] {
            assert!(
                Args::try_parse_from(["view", "--rows", rows, "--cols", cols, "form.html"])
                    .is_err()
            );
        }
    }
}
