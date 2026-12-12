pub use laztty_ghostty::{ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat};
pub(crate) use laztty_ghostty::{ClipboardCommand, password};

use base64::{Engine, engine::general_purpose::STANDARD};

/// The latest complete OSC 52 query of the standard clipboard. Ghostty's read
/// callback must reply before it returns, so the pane keeps the query and its
/// terminator until the host decides. A later query supersedes an earlier one.
#[derive(Default)]
pub(crate) struct LegacyReads {
    next: u64,
    pending: Option<(u64, u8)>,
    announced: u64,
}

impl LegacyReads {
    pub fn query(&mut self, terminator: u8) {
        self.next += 1;
        self.pending = Some((self.next, terminator));
    }

    /// A query not yet offered to the host.
    pub fn take_new(&mut self) -> Option<u64> {
        let (id, _) = self.pending?;
        (id != self.announced).then(|| {
            self.announced = id;
            id
        })
    }

    /// Release the query. Only the current query yields a reply, and only once.
    pub fn answer(&mut self, id: u64, text: Option<&str>) -> Option<Vec<u8>> {
        let (_, terminator) = self.pending.filter(|(pending, _)| *pending == id)?;
        self.pending = None;
        let text = text?;
        let mut reply = b"\x1b]52;c;".to_vec();
        reply.extend(STANDARD.encode(text).bytes());
        reply.extend_from_slice(if terminator == 0x07 {
            b"\x07"
        } else {
            b"\x1b\\"
        });
        Some(reply)
    }

    /// A full reset (RIS) ends the program's query; a later answer is ignored.
    pub fn reset(&mut self) {
        self.pending = None;
    }

    #[cfg(test)]
    pub fn pending(&self) -> Option<u64> {
        self.pending.map(|(id, _)| id)
    }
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

    #[test]
    fn osc52_read_still_queues_legacy_query_and_recovers_after_callback_failure() {
        let (mut screen, mut controls, backend) = setup();
        screen.ghostty.fail_next_clipboard_begin = true;
        controls.advance(&mut screen, b"\x1b]52;c;?\x07");

        // No synchronous PTY reply from Ghostty; the legacy async query is queued.
        assert!(output(&mut screen).is_empty());
        let id = screen
            .clipboard_reads
            .take_new()
            .expect("legacy OSC 52 query must still be queued on callback failure");
        assert_eq!(
            screen.clipboard_reads.answer(id, Some("ok")),
            Some(b"\x1b]52;c;b2s=\x07".to_vec())
        );

        // Subsequent OSC 52 writes still succeed with clean clipboard state.
        controls.advance(&mut screen, b"\x1b]52;c;aGk=\x07");
        assert_eq!(
            backend.0.lock().unwrap().as_slice(),
            &[("text/plain".into(), b"hi".to_vec())]
        );
    }
}
