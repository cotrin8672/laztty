use super::{Frame, Underline, UnderlineStyle};
use std::ops::RangeInclusive;

// Terminal output may contain arbitrary OSC 8 targets. Only validated targets
// are handed to the desktop handler.
pub fn web_address(s: &str) -> bool {
    let Some((_, rest)) = s.split_once("://") else {
        return false;
    };
    if rest.starts_with('/')
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '<' | '>'))
    {
        return false;
    }
    url::Url::parse(s).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

/// The lexical part of a local Windows document link. No filesystem access:
/// this also runs during hover and on the terminal server.
pub fn file_link_path(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("file")
        || rest
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
        || rest.as_bytes().iter().enumerate().any(|(i, &b)| {
            b == b'%'
                && !rest
                    .as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return None;
    }
    let (host, path) = rest.split_once('/')?;
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let (drive, tail) = path.split_once('/')?;
    if !matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()) {
        return None;
    }
    let mut path = drive.to_owned();
    for segment in tail.split('/') {
        let segment = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .ok()?;
        if !safe_component(&segment) {
            return None;
        }
        path.push('\\');
        path.push_str(&segment);
    }
    let (_, ext) = path.rsplit_once('.')?;
    // Only inert document/image extensions, not executable/shortcut or generic
    // shell namespace items. Custom handlers receive the same validated inputs.
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "pdf"
            | "txt"
            | "md"
            | "csv"
            | "tex"
            | "docx"
            | "xlsx"
            | "pptx"
    )
    .then_some(path)
}

fn safe_component(s: &str) -> bool {
    if s.is_empty()
        || s.ends_with(['.', ' '])
        || s.chars().any(|c| {
            c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return false;
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !matches!(
        stem.strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT")),
        Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

pub fn link_address(s: &str) -> bool {
    web_address(s) || file_link_path(s).is_some()
}

pub fn underline_link(frame: &mut Frame, cells: RangeInclusive<usize>) {
    if cells.is_empty()
        || *cells.end()
            >= frame.cells.len() + frame.preceding.as_ref().map_or(0, |row| row.cells.len())
    {
        return;
    }
    let start = *cells.start();
    let end = *cells.end();
    let length = end - start + 1;
    let preceding_len = frame.preceding.as_ref().map_or(0, |row| row.cells.len());
    let mut touched = 0;
    if start < preceding_len
        && let Some(row) = &mut frame.preceding
    {
        for cell in row.cells.iter_mut().skip(start).take(length) {
            cell.underline.get_or_insert(Underline {
                style: UnderlineStyle::Single,
                color: None,
            });
            touched += 1;
        }
    }
    if end >= preceding_len && touched < length {
        let vp_skip = start.saturating_sub(preceding_len);
        for cell in frame
            .cells_mut()
            .iter_mut()
            .skip(vp_skip)
            .take(length - touched)
        {
            cell.underline.get_or_insert(Underline {
                style: UnderlineStyle::Single,
                color: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_document_uri_decodes_once_and_requires_an_absolute_drive_path() {
        for (url, expected) in [
            (
                "file:///C:/reports/figure%201.png",
                r"C:\reports\figure 1.png",
            ),
            ("FILE://localhost/D:/%E5%9B%B3.PDF", r"D:\図.PDF"),
            ("file:///c:/literal%2520.txt", r"c:\literal%20.txt"),
            ("file:///D:/folder/a%23b.csv", r"D:\folder\a#b.csv"),
        ] {
            assert_eq!(file_link_path(url).as_deref(), Some(expected), "{url}");
            assert!(link_address(url));
        }
    }

    #[test]
    fn unsafe_file_links_never_become_click_targets() {
        for uri in [
            "file://remote/C:/a.png",
            "file:////server/share/a.png",
            "file:///C:/%2Fserver/share/a.png",
            "file:///C:/%5cserver/a.png",
            "file:///C:/folder/%2e%2e/a.png",
            "file:///C:/folder/../a.png",
            "file:///C:/folder./a.png",
            "file:///C:/folder%20/a.png",
            "file:///C:/folder//a.png",
            "file:///C:/folder/a.txt%00.png",
            "file:///C:/folder/a.txt:other.jpg",
            "file:///C:/folder/a.lnk",
            "file:///C:/folder/a.LNK",
            "file:///C:/folder/a.pdf.",
            "file:///C:/folder/a.pdf%20",
            "file:///C:/folder/a.pdf%2fother.pdf",
            "file:///C:/folder/a.pdf%5cother.pdf",
            "file:///C:/folder/%43ON.png",
            "file:///C:/folder/COM1.PNG",
            "file:///C:/folder/a.exe",
            "file:///C:/folder/a.cmd",
            "file:///C:/folder/a.url",
            "file:///C:/folder/a.html",
            "file:///C:/folder/CON.png",
            "file:///C:/LPT%C2%B9/a.png",
            "file:///C:/NUL%20.txt",
            "file:///C:/a.png?query",
            "file:///C:/a.png#fragment",
            "file:///C:/a%ZZ.png",
            "file:///C:/a%.png",
            "file:///C:/a%FF.png",
            "file:///C/a.png",
            "file:///relative.png",
            "file:///C:/file",
            "file:///C:/",
            "file://localhost:123/C:/a.png",
            "ms-settings://",
        ] {
            assert_eq!(file_link_path(uri), None, "{uri}");
            assert!(!link_address(uri), "{uri}");
        }
    }
}
