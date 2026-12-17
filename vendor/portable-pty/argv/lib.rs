//! Windows command-line encoding shared by ConPTY and the native shell helper.
//! Extracted from portable-pty 0.9.0 (MIT, see ../LICENSE.md).
#![cfg(windows)]
#![forbid(unsafe_code)]

use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};

pub fn validate_image(image: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        image.is_absolute()
            && image
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && !image.as_os_str().encode_wide().any(|c| c == 0),
        "expected an absolute executable image"
    );
    Ok(())
}

/// No PATH or environment lookup. The approved image and argv[0] are independent.
pub fn resume_command_line(image: &Path, argv: &[String]) -> anyhow::Result<(Vec<u16>, Vec<u16>)> {
    anyhow::ensure!(!argv.is_empty(), "missing application");
    validate_image(image)?;
    encode(image.as_os_str(), argv, true)
}

/// CommandBuilder also supports ordinary launches without an explicit image.
pub fn encode(
    exe: &OsStr,
    args: &[impl AsRef<OsStr>],
    exact: bool,
) -> anyhow::Result<(Vec<u16>, Vec<u16>)> {
    let mut cmdline = Vec::<u16>::new();
    if exact {
        // Windows parses argv[0] separately. Backslashes in this word
        // are literal, and an embedded quote cannot be represented.
        let first = args.first().and_then(|arg| arg.as_ref().to_str());
        let first = first
            .filter(|s| !s.is_empty() && !s.contains(['\0', '"']))
            .ok_or_else(|| anyhow::anyhow!("invalid application name"))?;
        cmdline.push(b'"' as u16);
        cmdline.extend(first.encode_utf16());
        cmdline.push(b'"' as u16);
    } else {
        append_quoted(exe, &mut cmdline);
    }

    // Ensure that we nul terminate the module name, otherwise we'll
    // ask CreateProcessW to start something random!
    let mut exe: Vec<u16> = exe.encode_wide().collect();
    exe.push(0);

    for arg in args.iter().skip(1) {
        let arg = arg.as_ref();
        cmdline.push(' ' as u16);
        anyhow::ensure!(
            !arg.encode_wide().any(|c| c == 0),
            "invalid encoding for command line argument"
        );
        append_quoted(arg, &mut cmdline);
    }
    // Ensure that the command line is nul terminated too!
    cmdline.push(0);
    Ok((exe, cmdline))
}

// Borrowed from https://github.com/hniksic/rust-subprocess/blob/873dfed165173e52907beb87118b2c0c05d8b8a1/src/popen.rs#L1117
// which in turn was translated from ArgvQuote at http://tinyurl.com/zmgtnls
fn append_quoted(arg: &OsStr, cmdline: &mut Vec<u16>) {
    if !arg.is_empty()
        && !arg.encode_wide().any(|c| {
            c == ' ' as u16
                || c == '\t' as u16
                || c == '\n' as u16
                || c == '\x0b' as u16
                || c == '\"' as u16
        })
    {
        cmdline.extend(arg.encode_wide());
        return;
    }
    cmdline.push('"' as u16);

    let arg: Vec<_> = arg.encode_wide().collect();
    let mut i = 0;
    while i < arg.len() {
        let mut num_backslashes = 0;
        while i < arg.len() && arg[i] == '\\' as u16 {
            i += 1;
            num_backslashes += 1;
        }

        if i == arg.len() {
            for _ in 0..num_backslashes * 2 {
                cmdline.push('\\' as u16);
            }
            break;
        } else if arg[i] == b'"' as u16 {
            for _ in 0..num_backslashes * 2 + 1 {
                cmdline.push('\\' as u16);
            }
            cmdline.push(arg[i]);
        } else {
            for _ in 0..num_backslashes {
                cmdline.push('\\' as u16);
            }
            cmdline.push(arg[i]);
        }
        i += 1;
    }
    cmdline.push('"' as u16);
}
