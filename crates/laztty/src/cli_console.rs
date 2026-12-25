use anyhow::{Context, Result};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::io::AsRawHandle,
    ptr,
};
use windows_sys::Win32::System::Console::{
    ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
    SetConsoleCtrlHandler, SetConsoleMode, WriteConsoleW,
};

pub(crate) fn open_console() -> Result<File> {
    // The shell may have redirected stdout and disabled Ctrl+C for its children.
    // SAFETY: None and FALSE restore the default Ctrl+C behavior in this process.
    if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
        return Err(io::Error::last_os_error()).context("enable Ctrl+C in the pane");
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
        .context("open the pane's console output")
}

fn console_mode(console: &impl AsRawHandle) -> io::Result<u32> {
    let mut mode = 0;
    // SAFETY: `console` is an open file handle and `mode` is a valid out-pointer.
    if unsafe { GetConsoleMode(console.as_raw_handle(), &mut mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mode)
}

fn set_console_mode(console: &impl AsRawHandle, mode: u32) -> io::Result<()> {
    // SAFETY: `console` is an open console handle.
    if unsafe { SetConsoleMode(console.as_raw_handle(), mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn write_text(console: &impl AsRawHandle, text: &str) -> Result<()> {
    let encoded: Vec<u16> = text.encode_utf16().collect();
    let count = u32::try_from(encoded.len()).context("console output too large")?;
    let mut written = 0;
    // SAFETY: `console` is a valid console handle and `encoded` has `count` UTF-16 code units.
    let ok = unsafe {
        WriteConsoleW(
            console.as_raw_handle(),
            encoded.as_ptr().cast(),
            count,
            &mut written,
            ptr::null(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else if written != count {
        Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "console accepted a partial write",
        ))
    } else {
        Ok(())
    }
    .context("write to the pane's console")
}

pub(crate) fn write_console_vt(
    console: &impl AsRawHandle,
    texts: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<()> {
    let original = console_mode(console).context("read the pane's console output mode")?;
    let mode = original | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    if mode != original {
        set_console_mode(console, mode).context("enable virtual terminal output")?;
    }
    let write = texts
        .into_iter()
        .try_for_each(|text| write_text(console, text.as_ref()));
    let restore = if mode == original {
        Ok(())
    } else {
        set_console_mode(console, original).context("restore the pane's console output mode")
    };
    write?;
    restore.context("restore the pane's console output mode")
}
