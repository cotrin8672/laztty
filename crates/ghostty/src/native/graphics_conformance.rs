#[cfg(windows)]
#[test]
fn windows_media_requires_opt_in_and_windows_shm_is_unsupported() {
    use super::{NativeEvent, NativeTerminal};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::{fs, path::Path};

    fn query(terminal: &mut NativeTerminal, medium: char, payload: &[u8]) -> String {
        let payload = STANDARD.encode(payload);
        terminal.write(
            format!("\x1b_Ga=q,f=24,s=1,v=1,t={medium},S=3,O=2,i=37;{payload}\x1b\\",).as_bytes(),
        );
        let events = terminal.take_events();
        let [NativeEvent::PtyWrite(reply)] = events.as_slice() else {
            panic!("expected one Kitty query reply, got {events:?}");
        };
        let reply = std::str::from_utf8(reply).unwrap();
        reply
            .strip_prefix("\x1b_Gi=37;")
            .unwrap()
            .strip_suffix("\x1b\\")
            .unwrap()
            .to_owned()
    }

    fn bytes(path: &Path) -> &[u8] {
        path.to_str().unwrap().as_bytes()
    }

    let temp = tempfile::tempdir().unwrap();
    let allowed = temp.path().join("uploads");
    fs::create_dir(&allowed).unwrap();
    let regular = allowed.join("画像.rgb");
    let upload = allowed.join("tty-graphics-protocol-画像.rgb");
    let other = temp.path().join("tty-graphics-protocol-outside.rgb");
    for file in [&regular, &upload, &other] {
        fs::write(file, [1, 2, 7, 21, 80, 3, 4]).unwrap();
    }
    let mut terminal = NativeTerminal::new(24, 12).unwrap();
    assert_eq!(
        query(&mut terminal, 'f', bytes(&regular)),
        "EINVAL: unsupported medium"
    );
    assert_eq!(
        query(&mut terminal, 't', bytes(&upload)),
        "EINVAL: unsupported medium"
    );
    assert!(upload.is_file());

    terminal
        .inner
        .set_kitty_image_from_file_allowed(true)
        .unwrap()
        .set_kitty_image_from_shared_mem_allowed(true)
        .unwrap()
        .set_kitty_image_temp_file_dir(Some(&allowed))
        .unwrap();
    assert_eq!(query(&mut terminal, 'f', bytes(&regular)), "OK");
    assert!(regular.is_file());
    assert_eq!(
        query(&mut terminal, 's', b"laztty-kgp-probe"),
        "EINVAL: unsupported medium"
    );
    assert_eq!(
        query(&mut terminal, 't', bytes(&other)),
        "EINVAL: temporary file not in temp dir"
    );
    assert!(other.is_file());
    assert_eq!(query(&mut terminal, 't', bytes(&upload)), "OK");
    assert!(!upload.exists());
}
