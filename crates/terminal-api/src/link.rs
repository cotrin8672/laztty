use super::{Frame, Underline, UnderlineStyle};
use std::ops::RangeInclusive;

// Terminal output may contain arbitrary OSC 8 targets. Only web addresses
// are handed to the desktop URL handler.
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
