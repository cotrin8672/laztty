use std::io::{self, Read, Write};
use std::process::Stdio;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(args.ends_with(&[
        "--".into(),
        "fixture.invalid".into(),
        "cmd.exe /d /c laztty.exe __session-bridge".into()
    ]));
    let exe = std::env::current_exe()
        .unwrap()
        .with_file_name("laztty.exe");
    let mut child = std::process::Command::new(&exe)
        .arg("__session-bridge")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut bridge = child.stdout.take().unwrap();
    // The first reply is the JSON Hello even when subsequent messages use CBOR.
    // Save this one observation, then relay the original bytes unchanged.
    let mut header = [0; 4];
    bridge.read_exact(&mut header).unwrap();
    let size = u32::from_le_bytes(header) as usize;
    assert!((1..=8192).contains(&size), "invalid fixture Hello length");
    let mut hello = vec![0; size];
    bridge.read_exact(&mut hello).unwrap();
    let pending = exe.with_file_name("orzma-bridge-hello.tmp");
    std::fs::write(&pending, &hello).unwrap();
    std::fs::rename(pending, exe.with_file_name("orzma-bridge-hello.json")).unwrap();
    let mut stdout = io::stdout().lock();
    stdout.write_all(&header).unwrap();
    stdout.write_all(&hello).unwrap();
    stdout.flush().unwrap();
    let mut bytes = [0; 8192];
    loop {
        let count = bridge.read(&mut bytes).unwrap();
        if count == 0 {
            break;
        }
        stdout.write_all(&bytes[..count]).unwrap();
        stdout.flush().unwrap();
    }
    std::process::exit(child.wait().unwrap().code().unwrap_or(1));
}
