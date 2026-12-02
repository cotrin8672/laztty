use std::sync::Arc;

#[derive(Default)]
pub(crate) struct Directory(pub Option<Arc<str>>);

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
        let result = if is_url {
            let Some((_, path)) = value
                .strip_prefix("file://")
                .and_then(|s| s.split_once('/'))
            else {
                return;
            };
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
            self.0 = Some(result.into());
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
        for byte in b"\x1b]7;file://host/C:/a%20b/%E6%97%A5\x1b\\" {
            parser.advance(&mut dir, &[*byte]);
        }
        assert_eq!(dir.0.as_deref(), Some("/C:/a b/日"));
        parser.advance(
            &mut dir,
            b"\x1b]9;9;\"C:\\a;b\"\x07\x1b]7;file:///bad%xx\x07",
        );
        assert_eq!(dir.0.as_deref(), Some("C:\\a;b"));
    }
}
