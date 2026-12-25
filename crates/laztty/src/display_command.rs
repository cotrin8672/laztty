use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::{Parser, Subcommand};
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};
use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

use crate::{attach_cli, cli_console::write_console_vt};

const HTML_LIMIT: usize = 4 << 20;
const PNG_LIMIT: usize = 16 << 20;
const CHUNK: usize = 3 * 4096 / 4;

#[derive(Parser)]
#[command(
    name = "laztty display",
    about = "Send graphics to the terminal using its APC protocol."
)]
struct Args {
    /// Allow writing raw APC bytes to redirected stdout (does not display anything itself).
    #[arg(global = true, long)]
    emit: bool,
    #[command(subcommand)]
    media: Media,
}

#[derive(Subcommand)]
enum Media {
    /// Display a PNG using Kitty Graphics.
    Image {
        /// PNG file, or '-' to read stdin.
        file: PathBuf,
        /// Width in terminal cells (omit for natural size).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        cols: Option<u16>,
        /// Height in terminal cells (omit for natural size).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        rows: Option<u16>,
    },
    /// Display self-contained UTF-8 HTML using Orzma v2.
    Html {
        /// HTML file, or '-' to read stdin.
        file: PathBuf,
        /// Width in terminal cells (Orzma cursor placement: 1-400).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=400))]
        cols: u16,
        /// Height in terminal cells (Orzma cursor placement: 1-200).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=200))]
        rows: u16,
    },
}

// Both protocols use the same direct transfer framing. Nonfinal chunks are
// multiples of three bytes so no Base64 padding appears before the final one.
pub(crate) fn apc_frames<'a>(
    kind: char,
    header: &'a str,
    data: &'a [u8],
) -> impl Iterator<Item = String> + 'a {
    let count = data.len().div_ceil(CHUNK);
    data.chunks(CHUNK).enumerate().map(move |(index, chunk)| {
        let more = u8::from(index + 1 < count);
        let payload = STANDARD.encode(chunk);
        if index == 0 {
            format!("\x1b_{kind}{header},m={more};{payload}\x1b\\")
        } else {
            format!("\x1b_{kind}m={more};{payload}\x1b\\")
        }
    })
}

pub(super) fn run(args: impl Iterator<Item = String>) -> ExitCode {
    let args = match Args::try_parse_from(std::iter::once("laztty display".into()).chain(args)) {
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
    match display(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            attach_cli(STD_ERROR_HANDLE);
            // Direct CLI diagnostic; never mix text into the graphics stream.
            eprintln!("laztty display: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn read_bounded(reader: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= limit, "input exceeds {limit} bytes");
    ensure!(!data.is_empty(), "input is empty");
    Ok(data)
}

fn read_input(file: &Path, limit: usize) -> Result<Vec<u8>> {
    if file == Path::new("-") {
        attach_cli(STD_INPUT_HANDLE);
        read_bounded(io::stdin().lock(), limit)
    } else {
        read_bounded(
            File::open(file).with_context(|| format!("open {}", file.display()))?,
            limit,
        )
    }
}

fn prepare(media: Media) -> Result<(char, String, Vec<u8>)> {
    use std::fmt::Write as _;
    match media {
        Media::Image { file, cols, rows } => {
            let data = read_input(&file, PNG_LIMIT)?;
            ensure!(
                data.starts_with(b"\x89PNG\r\n\x1a\n"),
                "expected a PNG file"
            );
            let mut header = String::from("a=T,f=100,t=d,q=2");
            if let Some(cols) = cols {
                write!(header, ",c={cols}")?;
            }
            if let Some(rows) = rows {
                write!(header, ",r={rows}")?;
            }
            Ok(('G', header, data))
        }
        Media::Html { file, cols, rows } => {
            let data = read_input(&file, HTML_LIMIT)?;
            std::str::from_utf8(&data).context("HTML must be UTF-8")?;
            ensure!(!data.contains(&0), "HTML cannot contain NUL");
            // Orzma requires i or I, but I requires a reply. Use a nonzero id
            // to keep q=2 quiet and reduce collisions across invocations.
            let id = getrandom::u32()
                .map_err(|error| anyhow::anyhow!("select document id: {error}"))?
                .max(1);
            Ok(('O', format!("a=T,i={id},c={cols},r={rows},q=2"), data))
        }
    }
}

fn display(args: Args) -> Result<()> {
    ensure!(attach_cli(STD_OUTPUT_HANDLE), "stdout is unavailable");
    let stdout = io::stdout();
    let terminal = stdout.is_terminal();
    ensure!(
        terminal || args.emit,
        "stdout is redirected; use --emit to produce raw APC bytes, or run directly in a terminal"
    );
    let (kind, header, data) = prepare(args.media)?;
    if terminal {
        write_console_vt(&stdout, apc_frames(kind, &header, &data))?;
    } else {
        let mut out = stdout.lock();
        for frame in apc_frames(kind, &header, &data) {
            out.write_all(frame.as_bytes())?;
        }
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_boundaries_keep_metadata_and_padding_at_the_correct_ends() {
        for size in [
            1,
            2,
            3,
            CHUNK - 1,
            CHUNK,
            CHUNK + 1,
            CHUNK * 2,
            CHUNK * 2 + 2,
        ] {
            let data: Vec<_> = (0..size).map(|i| (i % 251) as u8).collect();
            for kind in ['G', 'O'] {
                let frames: Vec<_> = apc_frames(kind, "a=T,q=2", &data).collect();
                assert_eq!(frames.len(), size.div_ceil(CHUNK));
                let mut decoded = Vec::new();
                for (index, frame) in frames.iter().enumerate() {
                    let more = index + 1 < frames.len();
                    let body = frame
                        .strip_prefix(&format!("\x1b_{kind}"))
                        .unwrap()
                        .strip_suffix("\x1b\\")
                        .unwrap();
                    let (header, payload) = body.split_once(';').unwrap();
                    let m = format!("m={}", u8::from(more));
                    assert_eq!(
                        header,
                        if index == 0 {
                            format!("a=T,q=2,{m}")
                        } else {
                            m
                        }
                    );
                    assert!(payload.len() <= 4096);
                    if more {
                        assert_eq!(payload.len(), 4096);
                        assert!(!payload.contains('='));
                    }
                    decoded.extend(STANDARD.decode(payload).unwrap());
                }
                assert_eq!(decoded, data);
            }
        }
    }

    #[test]
    fn reads_at_most_the_limit_and_rejects_empty_input() {
        assert!(read_bounded(&[][..], 4).is_err());
        assert_eq!(read_bounded(&[42; 4][..], 4).unwrap(), [42; 4]);
        assert!(read_bounded(&[42; 5][..], 4).is_err());
    }
}
