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
            let mut decoded = Vec::with_capacity(path.len() + 1);
            decoded.push(b'/');
            let mut chars = path.bytes();
            while let Some(byte) = chars.next() {
                if byte == b'%' {
                    let mut hex = || chars.next().and_then(|b| char::from(b).to_digit(16));
                    let (Some(hi), Some(lo)) = (hex(), hex()) else {
                        return;
                    };
                    decoded.push((hi * 16 + lo) as u8);
                } else {
                    decoded.push(byte);
                }
            }
            let Ok(path) = String::from_utf8(decoded) else {
                return;
            };
            path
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
