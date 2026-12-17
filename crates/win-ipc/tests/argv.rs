#![cfg(windows)]

use laztty_win_ipc::resume_command_line;
use std::path::Path;

#[test]
fn shell_job_buffers_keep_the_exact_image_and_original_arguments() {
    let path = r"C:\Program Files\承認済み.EXE";
    let argv = [
        "別名 with spaces.exe",
        "",
        "☃️😀",
        "with\ttab",
        r#"a\"b"#,
        r"C:\with spaces\",
        r"C:\no-spaces\",
    ];
    let (image, line) = resume_command_line(Path::new(path), &argv.map(String::from)).unwrap();
    assert_eq!(String::from_utf16(&image).unwrap(), format!("{path}\0"));
    assert_eq!(
        String::from_utf16(&line).unwrap(),
        concat!(
            "\"別名 with spaces.exe\" \"\" ☃️😀 \"with\ttab\" ",
            r#""a\\\"b" "C:\with spaces\\" C:\no-spaces\"#,
            "\0",
        )
    );
}

#[test]
fn helper_rejects_unresolved_images_and_unrepresentable_arguments() {
    let app = Path::new(r"C:\bin\tool.exe");
    for path in ["tool.exe", r"C:tool.exe", r"C:\tool.cmd", "C:\\a\0b.exe"] {
        assert!(resume_command_line(Path::new(path), &["tool".into()]).is_err());
    }
    for argv in [&[][..], &[""], &["a\"b"], &["a\0b"], &["ok", "a\0b"]] {
        let args = argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(resume_command_line(app, &args).is_err());
    }
}
