#![forbid(unsafe_code)]

use super::{Frame, Screen, TerminalSession, Underline, UnderlineStyle};
use linkify::{LinkFinder, LinkKind};
use std::{
    collections::VecDeque,
    ops::{Range, RangeInclusive},
};

struct Link {
    target: String,
    cells: RangeInclusive<usize>,
}

struct LinkCell {
    text: String,
    target: Option<String>,
    hidden: bool,
    tail: bool,
    spacer: bool,
}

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

impl Screen {
    #[cfg(test)]
    fn link(&self, col: u16, row: i32, include_preceding: bool) -> Option<Link> {
        self.link_in_viewport(
            col,
            row,
            include_preceding && self.scroll_fraction > 0.0,
            self.ghostty.scroll_offset() as u32,
        )
    }

    fn link_in_viewport(
        &self,
        col: u16,
        row: i32,
        include_preceding: bool,
        offset: u32,
    ) -> Option<Link> {
        let terminal = &self.ghostty;
        let (cols, rows) = terminal.native().grid_size();
        if col >= cols || row < 0 && !include_preceding {
            return None;
        }
        let screen_row = i64::from(self.row_at_scroll_offset(row, offset, include_preceding)?);
        let width = i64::from(cols);
        let viewport = screen_row - i64::from(row);
        let preceding = i64::from(include_preceding && viewport > 0);
        let visible = (viewport - preceding) * width..(viewport + i64::from(rows)) * width;
        let end = (i64::from(terminal.native().history_rows()) + i64::from(rows)) * width;
        let index = screen_row * width + i64::from(col);
        find_link(
            index,
            width,
            visible,
            end,
            |i| {
                let cell = terminal.native().text_cell(
                    i.rem_euclid(width) as u16,
                    u32::try_from(i.div_euclid(width)).ok()?,
                    true,
                )?;
                Some(LinkCell {
                    tail: cell.tail(),
                    spacer: cell.spacer(),
                    text: cell.text,
                    target: cell.hyperlink,
                    hidden: cell.hidden,
                })
            },
            |row| u32::try_from(row).is_ok_and(|row| terminal.native().row_wrap(row)),
        )
    }

    #[cfg(test)]
    pub(crate) fn link_cells(
        &self,
        frame: &Frame,
        col: u16,
        row: i32,
    ) -> Option<RangeInclusive<usize>> {
        if frame.modes.mouse_reporting {
            return None;
        }
        self.link(col, row, frame.preceding.is_some())
            .map(|link| link.cells)
    }

    #[cfg(test)]
    fn decorate_link(&self, frame: &mut Frame, col: u16, row: i32) -> bool {
        let Some(cells) = self.link_cells(frame, col, row) else {
            return false;
        };
        underline_link(frame, cells);
        true
    }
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

fn find_link(
    index: i64,
    width: i64,
    visible: Range<i64>,
    end: i64,
    cell: impl Fn(i64) -> Option<LinkCell>,
    wraps: impl Fn(i64) -> bool,
) -> Option<Link> {
    struct CachedCells<F> {
        start: i64,
        entries: VecDeque<Option<LinkCell>>,
        fetch: F,
    }

    impl<F: Fn(i64) -> Option<LinkCell>> CachedCells<F> {
        fn new(origin: i64, fetch: F) -> Self {
            Self {
                start: origin,
                entries: VecDeque::new(),
                fetch,
            }
        }

        fn get(&mut self, index: i64) -> Option<&LinkCell> {
            if self.entries.is_empty() {
                self.start = index;
                self.entries.push_back((self.fetch)(index));
                return self.entries[0].as_ref();
            }
            if index < self.start {
                for i in (index..self.start).rev() {
                    self.entries.push_front((self.fetch)(i));
                }
                self.start = index;
                return self.entries[0].as_ref();
            }
            let end = self.start + self.entries.len() as i64;
            if index >= end {
                for i in end..=index {
                    self.entries.push_back((self.fetch)(i));
                }
            }
            let offset = usize::try_from(index - self.start).ok()?;
            self.entries.get(offset)?.as_ref()
        }
    }

    let mut cells = CachedCells::new(index, cell);
    let lead = if cells.get(index)?.tail && index.rem_euclid(width) > 0 {
        index - 1
    } else {
        index
    };
    let lead_cell = cells.get(lead)?;
    if lead_cell.hidden {
        return None;
    }
    let explicit = lead_cell.target.clone();
    if explicit.as_deref().is_some_and(|uri| !web_address(uri)) {
        return None;
    }
    let belongs = |cells: &mut CachedCells<_>, i: i64| {
        cells.get(i).is_some_and(|c| {
            !c.hidden
                && (c.target == explicit || c.spacer)
                && (explicit.is_some()
                    || c.spacer
                    || c.text.chars().next().is_some_and(|ch| !ch.is_whitespace()))
        })
    };
    if !belongs(&mut cells, index) {
        return None;
    }
    let joined_after = |i: i64| (i + 1).rem_euclid(width) != 0 || wraps(i.div_euclid(width));
    // An OSC 8 target is complete in each cell. Only its visible span is
    // needed for hover decoration. Plain URLs may start or end offscreen.
    let scan = if explicit.is_some() {
        visible.clone()
    } else {
        0..end
    };
    let (mut a, mut b) = (index, index);
    // Bound work on mouse motion over unbroken machine-generated output.
    while a > scan.start && joined_after(a - 1) && belongs(&mut cells, a - 1) {
        if explicit.is_none() && index - a >= 8192 {
            return None;
        }
        a -= 1;
    }
    while b + 1 < scan.end && joined_after(b) && belongs(&mut cells, b + 1) {
        if explicit.is_none() && b - a >= 8192 {
            return None;
        }
        b += 1;
    }
    let target = if let Some(link) = explicit {
        link
    } else {
        let mut text = String::new();
        let mut offsets = Vec::new();
        for i in a..=b {
            let c = cells.get(i)?;
            if !c.spacer {
                text.push_str(&c.text);
            }
            offsets.push(text.len());
        }
        let mut finder = LinkFinder::new();
        finder.kinds(&[LinkKind::Url]);
        let found = finder.links(&text).find(|link| {
            usize::try_from(lead - a)
                .ok()
                .and_then(|pos| offsets.get(pos))
                .is_some_and(|&p| p > link.start() && p <= link.end())
        })?;
        let start = offsets.partition_point(|&p| p <= found.start());
        let end = offsets.partition_point(|&p| p <= found.end());
        b = a + end as i64 - 1;
        a += start as i64;
        if !web_address(found.as_str()) {
            return None;
        }
        found.as_str().to_owned()
    };
    let cells = usize::try_from((a - visible.start).max(0)).ok()?
        ..=usize::try_from(b.min(visible.end - 1) - visible.start).ok()?;
    Some(Link { target, cells })
}

impl TerminalSession {
    /// Resolve a pointer against the requesting view, which may be scrolled
    /// independently from other attachments.
    pub fn link_from_frame(
        &self,
        col: u16,
        row: i32,
        offset: u32,
        revision: u64,
        preceding: bool,
    ) -> Option<(String, RangeInclusive<usize>)> {
        self.worker.query(move |screen| {
            if screen.revision != revision {
                return None;
            }
            let link = screen.link_in_viewport(col, row, preceding, offset)?;
            Some((link.target, link.cells))
        })
    }
}

#[cfg(test)]
mod tests;
