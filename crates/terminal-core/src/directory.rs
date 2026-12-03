use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Default)]
pub(crate) struct Directory {
    pub display: Option<Arc<str>>,
    source: Source,
}

#[derive(Default, PartialEq)]
enum Source {
    #[default]
    Title,
    Local,
    Remote,
}

impl Directory {
    pub fn title(&mut self, title: &str) {
        if self.source == Source::Title
            && self.display.as_deref() != Some(title)
            && (title == "~"
                || title.starts_with("~/")
                || title.starts_with("~\\")
                || Path::new(title).is_absolute())
        {
            self.display = Some(title.into());
        }
    }
}

impl super::TerminalSession {
    /// Text for a pane label, including remote directories reported by OSC 7.
    pub fn display_directory(&self) -> Option<std::sync::Arc<str>> {
        self.shared.screen.lock().unwrap().directory.display.clone()
    }

    pub fn working_directory(&self) -> Option<PathBuf> {
        let raw = {
            let screen = self.shared.screen.lock().unwrap();
            if screen.directory.source == Source::Remote {
                return None;
            }
            screen.directory.display.clone()?
        };
        let path = if raw.as_ref() == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
            std::env::home_dir()?.join(raw.get(2..).unwrap_or(""))
        } else {
            // OSC 7 represents a drive letter as /C:/path.
            PathBuf::from(
                raw.strip_prefix('/')
                    .filter(|_| cfg!(windows))
                    .filter(|s| s.as_bytes().get(1) == Some(&b':'))
                    .unwrap_or(&raw),
            )
        };
        (path.is_absolute() && path.is_dir()).then_some(path)
    }
}

impl alacritty_terminal::vte::Perform for Directory {
    fn osc_dispatch(&mut self, params: &[&[u8]], _: bool) {
        let (is_url, parts) = match params {
            [b"7", rest @ ..] => (true, rest),
            [b"9", b"9", rest @ ..] => (false, rest),
            _ => return,
        };
        if parts.is_empty() || parts.iter().map(|p| p.len() + 1).sum::<usize>() > 32768 {
            return;
        }
        let bytes = parts.join(&b';');
        let Ok(value) = std::str::from_utf8(&bytes) else {
            return;
        };
        let mut source = Source::Local;
        let result = if is_url {
            let Some((host, path)) = value
                .strip_prefix("file://")
                .and_then(|s| s.split_once('/'))
            else {
                return;
            };
            if !host.is_empty()
                && !host.eq_ignore_ascii_case("localhost")
                && !std::env::var("COMPUTERNAME").is_ok_and(|name| name.eq_ignore_ascii_case(host))
            {
                source = Source::Remote;
            }
            // The decoder preserves malformed escapes. OSC 7 rejects them.
            if path.bytes().enumerate().any(|(i, byte)| {
                byte == b'%'
                    && !path
                        .as_bytes()
                        .get(i + 1..i + 3)
                        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            }) {
                return;
            }
            let Ok(path) = percent_encoding::percent_decode_str(path).decode_utf8() else {
                return;
            };
            format!("/{path}")
        } else {
            value.trim_matches('"').to_string()
        };
        if !result.is_empty() && !result.chars().any(char::is_control) {
            self.display = Some(result.into());
            self.source = source;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::Perform;

    #[test]
    fn invalid_escapes_utf8_and_controls_preserve_the_previous_directory() {
        let mut dir = Directory::default();
        dir.osc_dispatch(&[b"7", b"file://localhost/C:/a%20b/%E6%97%A5/%25"], false);
        assert_eq!(dir.display.as_deref(), Some("/C:/a b/日/%"));
        assert!(dir.source == Source::Local);
        for invalid in ["%", "%A", "%GG", "%00", "%0A", "%7F", "%C3%28", "%FF"] {
            let url = format!("file://remote/C:/{invalid}");
            dir.osc_dispatch(&[b"7", url.as_bytes()], false);
            assert_eq!(dir.display.as_deref(), Some("/C:/a b/日/%"), "{invalid}");
            assert!(dir.source == Source::Local);
        }
    }

    #[test]
    fn local_hosts_and_remote_display_policy_are_preserved() {
        let mut dir = Directory::default();
        for host in ["".to_owned(), "LOCALHOST".into()]
            .into_iter()
            .chain(std::env::var("COMPUTERNAME").ok())
        {
            let url = format!("file://{host}/C:/local");
            dir.osc_dispatch(&[b"7", url.as_bytes()], false);
            assert!(dir.source == Source::Local, "{host}");
        }
        dir.osc_dispatch(&[b"7", b"file://laztty-remote.invalid/home/user"], false);
        assert_eq!(dir.display.as_deref(), Some("/home/user"));
        assert!(dir.source == Source::Remote);
        dir.title("C:\\local");
        assert_eq!(dir.display.as_deref(), Some("/home/user"));
    }

    #[test]
    fn reports_work_across_reads_and_invalid_paths_keep_the_previous_directory() {
        let mut parser = alacritty_terminal::vte::Parser::new();
        let mut dir = Directory::default();
        dir.title("~/work");
        dir.title("Neovim");
        assert_eq!(dir.display.as_deref(), Some("~/work"));
        for byte in b"\x1b]7;file://host/C:/a%20b/%E6%97%A5\x1b\\" {
            parser.advance(&mut dir, &[*byte]);
        }
        assert_eq!(dir.display.as_deref(), Some("/C:/a b/日"));
        parser.advance(
            &mut dir,
            b"\x1b]9;9;\"C:\\a;b\"\x07\x1b]7;file:///bad%xx\x07",
        );
        assert_eq!(dir.display.as_deref(), Some("C:\\a;b"));
        dir.title("~/other");
        assert_eq!(dir.display.as_deref(), Some("C:\\a;b"));
    }
}
