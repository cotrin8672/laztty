//! Trace Kitty graphics APC at the master side of the same PTY laztty opens.
use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::time::Duration;

const QUERY: &[u8] = b"\x1b_Ga=q,i=42,f=24,s=1,v=1,t=d;AP8A\x1b\\";
const PAINT: &[u8] = b"\x1b_Ga=T,i=43,f=24,s=1,v=1,t=d;/wAA\x1b\\";

#[cfg(windows)]
fn enable_vt_output() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleMode(handle: *mut std::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut std::ffi::c_void, mode: u32) -> i32;
    }
    let handle = std::io::stdout().as_raw_handle();
    let mut mode = 0;
    ensure!(
        // SAFETY: `handle` is the live stdout handle and `mode` is a valid out-pointer.
        unsafe { GetConsoleMode(handle, &mut mode) } != 0,
        "stdout requires a console"
    );
    ensure!(
        // SAFETY: `handle` is the live stdout console handle verified by `GetConsoleMode`.
        unsafe { SetConsoleMode(handle, mode | 0x5) } != 0,
        "SetConsoleMode failed"
    );
    Ok(())
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--emit") {
        #[cfg(windows)]
        enable_vt_output()?;
        let mut out = std::io::stdout().lock();
        for bytes in [
            b"KGP_BEGIN\r\n".as_slice(),
            QUERY,
            PAINT,
            b"\r\nKGP_END\r\n",
        ] {
            out.write_all(bytes)?;
            out.flush()?;
            std::thread::sleep(Duration::from_millis(70));
        }
        return Ok(());
    }

    let pair = native_pty_system().openpty(PtySize::default())?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let mut command = CommandBuilder::new(std::env::current_exe()?);
    command.arg("--emit");
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    let mut stream = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let contains = |bytes: &[u8], part: &[u8]| bytes.windows(part.len()).any(|v| v == part);
    let mut replied = false;
    while !contains(&stream, b"KGP_END") {
        let data = rx
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .context("waiting for the end marker from the PTY child")?;
        stream.extend(data);
        if !replied && contains(&stream, b"\x1b[6n") {
            writer.write_all(b"\x1b[1;1R")?;
            writer.flush()?;
            replied = true;
        }
    }
    ensure!(child.wait()?.success(), "PTY child failed");
    ensure!(
        contains(&stream, b"KGP_BEGIN"),
        "missing ordinary text from child"
    );
    let query = contains(&stream, QUERY);
    let paint = contains(&stream, PAINT);
    println!(
        "Text markers: both received. Raw PTY bytes through end marker: {}",
        stream.len()
    );
    println!("Kitty query APC intact: {query}. Transmit/display APC intact: {paint}.");
    println!("PTY trace: {}", stream.escape_ascii());
    if std::env::args().any(|arg| arg == "--require-apc") {
        ensure!(
            query && paint,
            "PTY did not carry both Kitty APC frames intact"
        );
    }
    Ok(())
}
