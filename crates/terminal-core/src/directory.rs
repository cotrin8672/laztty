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

#[derive(Clone, Copy)]
pub(crate) enum DirectoryReport {
    FileUri,
    WindowsPath,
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
        self.latest_display().frame.directory.clone()
    }

    pub fn working_directory(&self) -> Option<PathBuf> {
        let raw = self.worker.query(|screen| {
            if screen.directory.source == Source::Remote {
                None
            } else {
                screen.directory.display.clone()
            }
        })?;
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

impl Directory {
    pub(crate) fn report(&mut self, report: DirectoryReport, value: &str) {
        let mut source = Source::Local;
        let result = if matches!(report, DirectoryReport::FileUri) {
            if value.chars().any(char::is_control) {
                return;
            }
            let Ok(url) = url::Url::parse(value) else {
                return;
            };
            if url.scheme() != "file" || url.query().is_some() || url.fragment().is_some() {
                return;
            }
            if let Some(host) = url.host_str()
                && !host.is_empty()
                && !host.eq_ignore_ascii_case("localhost")
                && !std::env::var("COMPUTERNAME").is_ok_and(|name| name.eq_ignore_ascii_case(host))
            {
                source = Source::Remote;
            }
            let path = url.path();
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
            let Ok(decoded) = percent_encoding::percent_decode_str(path).decode_utf8() else {
                return;
            };
            // `url::Url::parse` collapses local UNC file URIs (e.g.
            // `file:////server/share`, `file://localhost//server/share`, and
            // backslash variants like `file://\\server\share`) into a single
            // leading slash (`/server/share`). Restore the UNC `//` prefix so
            // `working_directory` keeps an absolute path.
            if source == Source::Local
                && has_unc_file_uri_prefix(value)
                && decoded.starts_with('/')
                && !decoded.starts_with("//")
            {
                format!("/{decoded}")
            } else {
                decoded.into_owned()
            }
        } else {
            value.trim_matches('"').to_string()
        };
        if !result.is_empty() && !result.chars().any(char::is_control) {
            self.display = Some(result.into());
            self.source = source;
        }
    }
}

fn has_unc_file_uri_prefix(value: &str) -> bool {
    let Some(prefix) = value.get(..7) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case("file://") {
        return false;
    }
    let rest = &value[7..];
    let Some(path_start) = rest.find(['/', '\\']) else {
        return false;
    };
    let bytes = &rest.as_bytes()[path_start..];
    bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Screen, Size, control_strings::ControlStrings};

    #[test]
    fn invalid_escapes_utf8_and_controls_preserve_the_previous_directory() {
        let mut dir = Directory::default();
        dir.report(
            DirectoryReport::FileUri,
            "file://localhost/C:/a%20b/%E6%97%A5/%25",
        );
        assert_eq!(dir.display.as_deref(), Some("/C:/a b/日/%"));
        assert!(dir.source == Source::Local);
        for invalid in ["%", "%A", "%GG", "%00", "%0A", "%7F", "%C3%28", "%FF"] {
            let url = format!("file://remote/C:/{invalid}");
            dir.report(DirectoryReport::FileUri, &url);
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
            dir.report(DirectoryReport::FileUri, &url);
            assert!(dir.source == Source::Local, "{host}");
        }
        dir.report(
            DirectoryReport::FileUri,
            "file://laztty-remote.invalid/home/user",
        );
        assert_eq!(dir.display.as_deref(), Some("/home/user"));
        assert!(dir.source == Source::Remote);
        dir.title("C:\\local");
        assert_eq!(dir.display.as_deref(), Some("/home/user"));

        // Windows drive URIs without a leading third slash stay local, while
        // queries, fragments, and raw control characters are rejected.
        dir.report(DirectoryReport::FileUri, "file://C:/Users/local");
        assert_eq!(dir.display.as_deref(), Some("/C:/Users/local"));
        assert!(dir.source == Source::Local);
        for rejected in [
            "file:///C:/Users/local?query=1",
            "file:///C:/Users/local#frag",
            "file:///C:/Users/\tlocal",
            "https://example.org/path",
        ] {
            dir.report(DirectoryReport::FileUri, rejected);
            assert_eq!(
                dir.display.as_deref(),
                Some("/C:/Users/local"),
                "{rejected}"
            );
        }
    }

    #[test]
    fn reports_work_across_reads_and_invalid_paths_keep_the_previous_directory() {
        let mut controls = ControlStrings::default();
        let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
        screen.directory.title("~/work");
        screen.directory.title("Neovim");
        assert_eq!(screen.directory.display.as_deref(), Some("~/work"));
        for byte in b"\x1b]7;file://host/C:/a%20b/%E6%97%A5\x1b\\" {
            controls.advance(&mut screen, &[*byte]);
        }
        assert_eq!(screen.directory.display.as_deref(), Some("/C:/a b/日"));
        controls.advance(
            &mut screen,
            b"\x1b]9;9;\"C:\\a;b\"\x07\x1b]7;file:///bad%xx\x07\x1b]7;/bare\x07",
        );
        assert_eq!(screen.directory.display.as_deref(), Some("C:\\a;b"));
        screen.directory.title("~/other");
        assert_eq!(screen.directory.display.as_deref(), Some("C:\\a;b"));

        controls.advance(
            &mut screen,
            b"\x1b]1337;CurrentDir=file://localhost/ignored\x07\x1b]7;not-a-file-uri\x07",
        );
        assert_eq!(screen.directory.display.as_deref(), Some("C:\\a;b"));
    }

    #[test]
    fn directory_reports_wait_for_complete_st_and_leave_the_next_escape_intact() {
        let mut controls = ControlStrings::default();
        let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
        controls.advance(&mut screen, b"\x1b]7;file://localhost/old\x07");
        assert_eq!(screen.directory.display.as_deref(), Some("/old"));

        for body in [b"\x1b]7;file://remote/new".as_slice(), b"\x1b]9;9;C:\\new"] {
            for cancelled in [b"\x18".as_slice(), b"\x1a", b"\x1b[31m"] {
                controls.advance(&mut screen, body);
                controls.advance(&mut screen, &cancelled[..1]);
                screen.collect_native_events();
                assert_eq!(screen.directory.display.as_deref(), Some("/old"));
                assert!(screen.directory.source == Source::Local);
                controls.advance(&mut screen, &cancelled[1..]);
                screen.collect_native_events();
                assert_eq!(screen.directory.display.as_deref(), Some("/old"));
            }
        }
        controls.advance(&mut screen, b"X");
        let frame = screen.frame();
        assert_ne!(frame.cells[0].fg, frame.default_fg);
        assert_eq!(frame.cells[0].text, "X");

        controls.advance(&mut screen, b"\x1b]7;file://remote/new\x1b");
        assert_eq!(screen.directory.display.as_deref(), Some("/old"));
        screen.ghostty.clear_scrollback();
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.directory.display.as_deref(), Some("/new"));
        assert!(screen.directory.source == Source::Remote);
    }

    #[test]
    fn a_path_in_the_title_only_affects_directory_after_termination() {
        let mut controls = ControlStrings::default();
        let mut screen = Screen::new(Size::new(8, 2).unwrap()).unwrap();
        controls.advance(&mut screen, b"\x1b]2;~/old\x07");
        controls.advance(&mut screen, b"\x1b]0;~/cancelled\x1b");
        screen.collect_native_events();
        assert_eq!(screen.title, "~/old");
        assert_eq!(screen.directory.display.as_deref(), Some("~/old"));
        controls.advance(&mut screen, b"]0;~/new\x1b");
        screen.collect_native_events();
        assert_eq!(screen.title, "~/old");
        assert_eq!(screen.directory.display.as_deref(), Some("~/old"));
        controls.advance(&mut screen, b"\\");
        assert_eq!(screen.title, "~/new");
        assert_eq!(screen.directory.display.as_deref(), Some("~/new"));
    }

    #[test]
    fn unc_and_local_drive_file_uris_preserve_expected_paths_and_locality() {
        let mut dir = Directory::default();

        // Local UNC paths with empty host (`file:////server/share...`) must
        // keep the leading `//` so Windows treats them as absolute UNC paths.
        dir.report(DirectoryReport::FileUri, "file:////server/share");
        assert_eq!(dir.display.as_deref(), Some("//server/share"));
        assert!(dir.source == Source::Local);
        #[cfg(windows)]
        assert!(Path::new(dir.display.as_deref().unwrap()).is_absolute());

        dir.report(
            DirectoryReport::FileUri,
            "file:////server/share/dir%20one/%E6%97%A5",
        );
        assert_eq!(dir.display.as_deref(), Some("//server/share/dir one/日"));
        assert!(dir.source == Source::Local);

        dir.report(DirectoryReport::FileUri, "file://///server/share/dir");
        assert_eq!(dir.display.as_deref(), Some("//server/share/dir"));
        assert!(dir.source == Source::Local);

        // `localhost` and backslash UNC forms must also preserve the leading `//`.
        for uri in [
            "file://localhost//server/share",
            "file://localhost//server/share/",
            r"file://\\server\share",
            r"file:///\\server\share",
            r"file://localhost\\server\share",
            r"file://localhost/\\server\share",
        ] {
            dir.report(DirectoryReport::FileUri, uri);
            let expected = if uri.ends_with('/') {
                "//server/share/"
            } else {
                "//server/share"
            };
            assert_eq!(dir.display.as_deref(), Some(expected), "{uri}");
            assert!(dir.source == Source::Local, "{uri}");
        }

        // `file://server/share` names a non-local host in OSC 7, so it stays
        // remote rather than being treated as a local path.
        dir.report(DirectoryReport::FileUri, "file://server/share");
        assert_eq!(dir.display.as_deref(), Some("/share"));
        assert!(dir.source == Source::Remote);

        // Local Windows drive paths work with both `file:///C:/...` and `file://C:/...`.
        for uri in ["file:///C:/Users/local", "file://C:/Users/local"] {
            dir.report(DirectoryReport::FileUri, uri);
            assert_eq!(dir.display.as_deref(), Some("/C:/Users/local"), "{uri}");
            assert!(dir.source == Source::Local, "{uri}");
        }
    }

    #[test]
    fn url_parser_normalizes_dot_segments_and_rejects_queries_and_fragments() {
        let mut dir = Directory::default();

        dir.report(DirectoryReport::FileUri, "file:///C:/a/./b/../c");
        assert_eq!(dir.display.as_deref(), Some("/C:/a/c"));
        assert!(dir.source == Source::Local);

        dir.report(DirectoryReport::FileUri, "file:////server/share/a/../b");
        assert_eq!(dir.display.as_deref(), Some("//server/share/b"));
        assert!(dir.source == Source::Local);

        for rejected in [
            "file:///C:/a?x=1",
            "file:///C:/a#frag",
            "file:////server/share?x=1",
            "file:////server/share#frag",
            "file:///C:/a\nb",
        ] {
            dir.report(DirectoryReport::FileUri, rejected);
            assert_eq!(
                dir.display.as_deref(),
                Some("//server/share/b"),
                "{rejected}"
            );
            assert!(dir.source == Source::Local, "{rejected}");
        }
    }
}
