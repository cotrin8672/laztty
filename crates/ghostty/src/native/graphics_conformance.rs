use super::{KittyGraphicsOptions, NativeTerminal};

#[test]
fn kitty_storage_limit_is_per_screen_and_survives_reset() {
    let mut terminal = NativeTerminal::new(24, 12).unwrap();
    assert_eq!(
        terminal.inner.kitty_image_storage_limit().unwrap(),
        64 << 20
    );
    terminal
        .set_kitty_graphics_options(KittyGraphicsOptions {
            image_storage_mib: 128,
            ..Default::default()
        })
        .unwrap();

    for sequence in [b"".as_slice(), b"\x1b[?1049h", b"\x1b[?1049l", b"\x1bc"] {
        terminal.write(sequence);
        assert_eq!(
            terminal.inner.kitty_image_storage_limit().unwrap(),
            128 << 20
        );
    }
}

#[cfg(windows)]
fn transfer(terminal: &mut NativeTerminal, control: &str, payload: &[u8]) -> String {
    use crate::NativeEvent;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let payload = STANDARD.encode(payload);
    terminal.write(format!("\x1b_Gf=24,s=1,v=1,i=37,{control};{payload}\x1b\\").as_bytes());
    let events = terminal.take_events();
    let [NativeEvent::PtyWrite(reply)] = events.as_slice() else {
        panic!("expected one Kitty reply, got {events:?}");
    };
    std::str::from_utf8(reply)
        .unwrap()
        .strip_prefix("\x1b_Gi=37;")
        .unwrap()
        .strip_suffix("\x1b\\")
        .unwrap()
        .to_owned()
}

#[cfg(windows)]
#[test]
fn kitty_file_media_respects_opt_in_and_temporary_file_ownership() {
    use std::{fs, path::Path};

    fn query(terminal: &mut NativeTerminal, medium: char, payload: &[u8]) -> String {
        transfer(terminal, &format!("a=q,t={medium},S=3,O=2"), payload)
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
        .set_kitty_graphics_options(KittyGraphicsOptions {
            allow_local_media: true,
            ..Default::default()
        })
        .unwrap();
    terminal
        .inner
        .set_kitty_image_temp_file_dir(Some(&allowed))
        .unwrap();
    assert_eq!(query(&mut terminal, 'f', bytes(&regular)), "OK");
    assert!(regular.is_file());
    assert_eq!(
        query(&mut terminal, 't', bytes(&other)),
        "EINVAL: temporary file not in temp dir"
    );
    assert!(other.is_file());
    assert_eq!(query(&mut terminal, 't', bytes(&upload)), "OK");
    assert!(!upload.exists());
}

#[cfg(windows)]
#[test]
fn kitty_storage_budget_controls_which_images_are_retained() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::io::{Seek, SeekFrom, Write};

    let mut image = tempfile::NamedTempFile::new().unwrap();
    let bytes = 768 * 512 * 4;
    image.as_file().set_len(bytes).unwrap();
    image.seek(SeekFrom::End(-4)).unwrap();
    image.write_all(&[7, 21, 80, 255]).unwrap();
    let path = STANDARD.encode(image.path().to_str().unwrap());
    let transmit = format!("\x1b_Ga=t,f=32,s=768,v=512,t=f,i=37,q=2;{path}\x1b\\");
    let mut terminal = NativeTerminal::new(24, 12).unwrap();
    for budget in [1, 2] {
        terminal
            .set_kitty_graphics_options(KittyGraphicsOptions {
                allow_local_media: true,
                image_storage_mib: budget,
            })
            .unwrap();
        terminal.write(transmit.as_bytes());
        let graphics = terminal.inner.kitty_graphics().unwrap();
        let stored = graphics.image(37);
        if budget == 1 {
            assert!(stored.is_none());
        } else {
            let stored = stored.unwrap();
            let rgba = stored.data().unwrap().unwrap();
            assert_eq!(rgba.len() as u64, bytes);
            assert_eq!(&rgba[rgba.len() - 4..], &[7, 21, 80, 255]);
        }
    }
}

#[cfg(windows)]
#[test]
fn kitty_windows_mapping_is_bounded_and_sender_owned() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    let unique = tempfile::tempdir().unwrap();
    let nonce = unique.path().file_name().unwrap().to_str().unwrap();
    let name = format!("laztty-kgp-{nonce}-画像");
    let payload = name.as_bytes();
    let mut writer = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(
            "$ErrorActionPreference = 'Stop'; \
             $mapping = [IO.MemoryMappedFiles.MemoryMappedFile]::CreateNew(\
                $env:LAZTTY_TEST_KGP_MAPPING, 4096); \
             try { \
                $view = $mapping.CreateViewAccessor(); \
                try { $view.WriteArray(0, [byte[]](1,2,7,21,80), 0, 5) } \
                finally { $view.Dispose() }; \
                [Console]::WriteLine('READY'); \
                $null = [Console]::ReadLine() \
             } finally { $mapping.Dispose() }",
        )
        .env("LAZTTY_TEST_KGP_MAPPING", &name)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = writer.stdout.take().unwrap();
    let (ready, wait_ready) = mpsc::channel();
    thread::spawn(move || {
        let mut ready_line = String::new();
        BufReader::new(stdout).read_line(&mut ready_line).unwrap();
        let _ = ready.send(ready_line);
    });
    assert_eq!(
        wait_ready
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .trim(),
        "READY"
    );

    let mut terminal = NativeTerminal::new(24, 12).unwrap();
    let local = KittyGraphicsOptions {
        allow_local_media: true,
        ..Default::default()
    };
    assert_eq!(transfer(&mut terminal, "a=q,t=d", &[7, 21, 80]), "OK");
    for policy in [KittyGraphicsOptions::default(), local.for_local_pty(false)] {
        terminal.set_kitty_graphics_options(policy).unwrap();
        assert_eq!(
            transfer(&mut terminal, "a=q,t=s,O=2", payload),
            "EINVAL: unsupported medium"
        );
    }
    terminal.set_kitty_graphics_options(local).unwrap();
    let reply = transfer(&mut terminal, "a=q,t=s,O=2", payload);
    if reply == "EINVAL: unsupported medium"
        && std::env::var_os("LAZTTY_REQUIRE_WINDOWS_KGP_SHM").is_none()
    {
        // Bare Cargo can link the unpatched upstream library.
        drop(writer.stdin.take());
        assert!(writer.wait().unwrap().success());
        return;
    }
    assert_eq!(reply, "OK");
    assert_eq!(transfer(&mut terminal, "a=t,t=s,S=3,O=2", payload), "OK");
    let graphics = terminal.inner.kitty_graphics().unwrap();
    assert_eq!(
        graphics.image(37).unwrap().data().unwrap().unwrap(),
        [7, 21, 80]
    );

    let qualified_name = format!("Local\\{name}");
    assert_eq!(
        transfer(&mut terminal, "a=q,t=s,O=2", qualified_name.as_bytes()),
        "OK"
    );
    let invalid_name = format!("{name}\0suffix");
    assert_eq!(
        transfer(&mut terminal, "a=q,t=s,O=2", invalid_name.as_bytes()),
        "EINVAL: invalid data"
    );
    for control in ["a=q,t=s,S=3,O=4095", "a=q,t=s,S=4294967295,O=2"] {
        assert_eq!(
            transfer(&mut terminal, control, payload),
            "EINVAL: invalid data"
        );
    }
    drop(writer.stdin.take());
    assert!(writer.wait().unwrap().success());
    assert_eq!(
        transfer(&mut terminal, "a=q,t=s,O=2", payload),
        "EINVAL: invalid data"
    );
}
