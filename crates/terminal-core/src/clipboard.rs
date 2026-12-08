/// A representation captured by an explicit paste action.
pub struct ClipboardData {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

pub struct ClipboardFormat<'a> {
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardError {
    Unsupported,
    Busy,
    InvalidData,
    Io,
}

/// Synchronous operations on the host clipboard. These can run on the PTY
/// parser thread and must never wait for the terminal window thread.
pub trait ClipboardBackend: Send + Sync {
    /// Called after the PTY is opened so the host can check its transport.
    fn supports_kitty(&self) -> bool;
    fn formats(&self) -> Vec<&'static str>;
    fn write(&self, contents: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError>;
}

pub(crate) enum ClipboardCommand {
    LegacyWrite,
    LegacyRead,
    Kitty(Option<Vec<u8>>),
}

pub(crate) fn password(metadata: &[u8]) -> Option<&[u8]> {
    metadata
        .split(|&byte| byte == b':')
        .find_map(|field| field.strip_prefix(b"pw="))
        .filter(|value| (1..=128).contains(&value.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Screen, Size, control_strings::ControlStrings};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Clipboard(Mutex<Vec<(String, Vec<u8>)>>);

    impl ClipboardBackend for Clipboard {
        fn supports_kitty(&self) -> bool {
            true
        }

        fn formats(&self) -> Vec<&'static str> {
            vec!["text/plain", "text/html"]
        }

        fn write(&self, contents: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError> {
            *self.0.lock().unwrap() = contents
                .iter()
                .map(|item| (item.mime.to_owned(), item.bytes.to_vec()))
                .collect();
            Ok(())
        }
    }

    fn setup() -> (Screen, ControlStrings, Arc<Clipboard>) {
        let mut screen = Screen::new(Size::new(20, 4).unwrap()).unwrap();
        let backend = Arc::new(Clipboard::default());
        screen.ghostty.install_clipboard(backend.clone()).unwrap();
        (screen, ControlStrings::default(), backend)
    }

    fn output(screen: &mut Screen) -> String {
        String::from_utf8(screen.take_replies().concat()).unwrap()
    }

    #[test]
    fn kitty_write_replies_after_st_and_commits_all_mime_types() {
        let (mut screen, mut controls, backend) = setup();
        let seq = b"\x1b]5522;type=write:id=probe\x1b\\\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;eA==\x1b\\\x1b]5522;type=wdata:mime=dGV4dC9odG1s;PGI+eDwvYj4=\x1b\\\x1b]5522;type=wdata\x1b";
        for byte in seq {
            controls.advance(&mut screen, std::slice::from_ref(byte));
        }
        assert!(backend.0.lock().unwrap().is_empty());
        assert!(output(&mut screen).is_empty());
        controls.advance(&mut screen, b"\\");
        assert_eq!(
            backend.0.lock().unwrap().as_slice(),
            &[
                ("text/plain".into(), b"x".to_vec()),
                ("text/html".into(), b"<b>x</b>".to_vec()),
            ]
        );
        assert!(output(&mut screen).contains("type=write:status=DONE:id=probe"));
    }

    #[test]
    fn kitty_paste_password_can_only_read_its_own_snapshot_once() {
        let (mut screen, mut controls, _) = setup();
        controls.advance(&mut screen, b"\x1b[?5522h\x1b[?5522$p");
        assert_eq!(output(&mut screen), "\x1b[?5522;1$y");
        let mut paste = |bytes: &[u8]| {
            let contents = vec![ClipboardData {
                mime: "text/plain",
                bytes: bytes.to_vec(),
            }];
            screen.ghostty.announce_clipboard(&contents).unwrap();
            let reply = output(&mut screen);
            let header = reply
                .strip_prefix("\x1b]5522;")
                .unwrap()
                .split('\x1b')
                .next()
                .unwrap();
            let pw = password(header.as_bytes()).unwrap().to_vec();
            screen.ghostty.remember_paste(reply.as_bytes(), contents);
            String::from_utf8(pw).unwrap()
        };
        let older = paste(b"ONE");
        let latest = paste(b"TWO");
        for (password, expected) in [
            (older.as_str(), "status=EPERM"),
            (latest.as_str(), ";VFdP"),
            (latest.as_str(), "status=EPERM"),
        ] {
            let query = format!(
                "\x1b]5522;type=read:pw={password}:name=UGFzdGUgZXZlbnQ=;dGV4dC9wbGFpbg==\x1b\\"
            );
            controls.advance(&mut screen, query.as_bytes());
            let reply = output(&mut screen);
            assert!(reply.contains(expected), "{reply:?}");
        }
        controls.advance(&mut screen, b"\x1b]52;c;?\x07");
        assert!(output(&mut screen).is_empty());
        controls.advance(&mut screen, b"\x1b]52;c;?\x1b");
        assert!(output(&mut screen).is_empty());
        controls.advance(&mut screen, b"\\");
        assert!(output(&mut screen).is_empty());
    }
}
