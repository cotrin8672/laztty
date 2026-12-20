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
        .spawn()
        .unwrap();
    std::fs::write(exe.with_file_name("orzma-bridge-started"), b"started").unwrap();
    std::process::exit(child.wait().unwrap().code().unwrap_or(1));
}
