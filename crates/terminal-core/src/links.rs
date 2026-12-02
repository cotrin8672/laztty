use super::{Frame, Screen, TerminalSession, Underline, UnderlineStyle};
use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::cell::Flags,
};
use linkify::{LinkFinder, LinkKind};
use std::{ops::RangeInclusive, sync::atomic::Ordering};

struct Link {
    target: String,
    cells: RangeInclusive<usize>,
}

// Terminal output may contain arbitrary OSC 8 targets. Only web addresses
// are handed to the desktop URL handler.
fn web_address(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .is_empty()
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '<' | '>'))
}

impl Screen {
    fn link(&self, col: u16, row: u16) -> Option<Link> {
        let grid = self.term.grid();
        let width = grid.columns() as i64;
        let viewport = -(grid.display_offset() as i64) * width;
        if usize::from(col) >= grid.columns() || usize::from(row) >= grid.screen_lines() {
            return None;
        }
        let index = viewport + i64::from(row) * width + i64::from(col);
        let cell = |i: i64| {
            &grid[Point::new(
                Line(i.div_euclid(width) as i32),
                Column(i.rem_euclid(width) as usize),
            )]
        };
        let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        let lead = if cell(index).flags.contains(Flags::WIDE_CHAR_SPACER) && col > 0 {
            index - 1
        } else {
            index
        };
        if cell(lead).flags.contains(Flags::HIDDEN) {
            return None;
        }
        let explicit = cell(lead).hyperlink();
        if explicit
            .as_ref()
            .is_some_and(|link| !web_address(link.uri()))
        {
            return None;
        }
        let belongs = |i| {
            let c = cell(i);
            !c.flags.contains(Flags::HIDDEN)
                && (c.hyperlink() == explicit || c.flags.intersects(spacer))
                && (explicit.is_some() || c.flags.intersects(spacer) || !c.c.is_whitespace())
        };
        if !belongs(index) {
            return None;
        }
        let joined_after =
            |i: i64| (i + 1).rem_euclid(width) != 0 || cell(i).flags.contains(Flags::WRAPLINE);
        let viewport_len = width * grid.screen_lines() as i64;
        // An OSC 8 target is complete in each cell. Only its visible span is
        // needed for hover decoration. Plain URLs may start or end offscreen.
        let (top, end) = if explicit.is_some() {
            (viewport, viewport + viewport_len)
        } else {
            (
                i64::from(grid.topmost_line().0) * width,
                (i64::from(grid.bottommost_line().0) + 1) * width,
            )
        };
        let (mut a, mut b) = (index, index);
        // Bound work on mouse motion over unbroken machine-generated output.
        while a > top && joined_after(a - 1) && belongs(a - 1) {
            if explicit.is_none() && index - a >= 8192 {
                return None;
            }
            a -= 1;
        }
        while b + 1 < end && joined_after(b) && belongs(b + 1) {
            if explicit.is_none() && b - a >= 8192 {
                return None;
            }
            b += 1;
        }
        let target = if let Some(link) = explicit {
            link.uri().to_owned()
        } else {
            let mut text = String::new();
            let mut offsets = Vec::new();
            for i in a..=b {
                let c = cell(i);
                if !c.flags.intersects(spacer) {
                    text.push(c.c);
                    if let Some(extra) = c.zerowidth() {
                        text.extend(extra);
                    }
                }
                offsets.push(text.len());
            }
            let mut finder = LinkFinder::new();
            finder.kinds(&[LinkKind::Url]);
            let found = finder.links(&text).find(|link| {
                let pos = (lead - a) as usize;
                offsets
                    .get(pos)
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
        let last = viewport_len - 1;
        Some(Link {
            target,
            cells: (a - viewport).max(0) as usize..=(b - viewport).min(last) as usize,
        })
    }
}

impl TerminalSession {
    pub fn link_target(&self, col: u16, row: u16) -> Option<String> {
        self.shared
            .screen
            .lock()
            .unwrap()
            .link(col, row)
            .map(|link| link.target)
    }

    pub fn snapshot_at_pointer(&self, col: u16, row: u16) -> (Frame, bool) {
        self.shared.pending.store(false, Ordering::Release);
        let screen = self.shared.screen.lock().unwrap();
        let mut frame = screen.frame();
        if !frame.modes.mouse_reporting
            && let Some(link) = screen.link(col, row)
        {
            for cell in &mut frame.cells[link.cells] {
                cell.underline.get_or_insert(Underline {
                    style: UnderlineStyle::Single,
                    color: None,
                });
            }
            return (frame, true);
        }
        (frame, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;
    use alacritty_terminal::{grid::Scroll, vte::ansi::Processor};

    #[test]
    fn urls_follow_soft_wraps_and_the_viewport_but_exclude_punctuation() {
        let mut screen = Screen::new(Size::new(12, 4).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut screen,
            "界 (https://example.org/a_(b)).\r\nnext\r\nlast".as_bytes(),
        );
        screen.term.scroll_display(Scroll::Top);
        let link = screen.link(3, 1).unwrap();
        assert_eq!(link.target, "https://example.org/a_(b)");
        assert_eq!(link.cells, 4..=28);
        assert!(screen.link(5, 2).is_none());
        assert!(screen.link(0, 0).is_none());
        screen.term.scroll_display(Scroll::Bottom);
        assert_eq!(screen.link(3, 0).unwrap().target, link.target);
    }

    #[test]
    fn explicit_labels_handle_wide_cells_and_end_at_osc_close() {
        let mut screen = Screen::new(Size::new(24, 3).unwrap());
        let mut parser: Processor = Processor::new();
        parser.advance(&mut screen, "\x1b]8;;https://example.org/別\x1b\\文 書\x1b]8;;\x1b\\!\r\n\x1b]8;;file:///C:/app.exe\x07local".as_bytes());
        for col in 0..5 {
            let link = screen.link(col, 0).unwrap();
            assert_eq!(link.target, "https://example.org/別");
            assert_eq!(link.cells, 0..=4);
        }
        assert!(screen.link(5, 0).is_none());
        assert!(screen.link(0, 1).is_none());
    }
}
