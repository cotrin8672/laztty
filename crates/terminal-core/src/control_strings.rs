use super::{Screen, directory::Directory};
use alacritty_terminal::{
    event::{Event, EventListener},
    term::cell::{Cell, Flags},
    vte::{
        Params, Parser, Perform,
        ansi::{Color, NamedColor, Processor},
    },
};
use std::fmt::Write;

// The ANSI processor does not expose OSC directory reports or DECRQSS to its Handler.
#[derive(Default)]
pub(crate) struct ControlStrings {
    parser: Parser,
    query: Query,
    waiting_for_st: bool,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Query {
    #[default]
    None,
    Empty,
    Sgr,
    Unsupported,
}

struct Receiver<'a> {
    directory: &'a mut Directory,
    query: &'a mut Query,
    finished: bool,
}

impl Perform for Receiver<'_> {
    fn osc_dispatch(&mut self, params: &[&[u8]], bell: bool) {
        self.directory.osc_dispatch(params, bell);
    }

    fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        *self.query =
            if !ignore && intermediates == b"$" && action == 'q' && params.iter().eq([&[0][..]]) {
                Query::Empty
            } else {
                Query::None
            };
    }

    fn put(&mut self, byte: u8) {
        *self.query = match (*self.query, byte) {
            (Query::None, _) => Query::None,
            (Query::Empty, b'm') => Query::Sgr,
            _ => Query::Unsupported,
        };
    }

    fn unhook(&mut self) {
        self.finished = *self.query != Query::None;
    }

    fn terminated(&self) -> bool {
        self.finished
    }
}

impl ControlStrings {
    pub fn advance(&mut self, ansi: &mut Processor, screen: &mut Screen, mut data: &[u8]) {
        while !data.is_empty() {
            if std::mem::take(&mut self.waiting_for_st) {
                if data[0] == b'\\' {
                    self.reply(screen);
                }
                self.query = Query::None;
            }
            let mut receiver = Receiver {
                directory: &mut screen.directory,
                query: &mut self.query,
                finished: false,
            };
            let n = self.parser.advance_until_terminated(&mut receiver, data);
            let finished = receiver.finished;
            // Apply attributes through the query before any later reset in the same PTY read.
            ansi.advance(screen, &data[..n]);
            if finished {
                match data[n - 1] {
                    0x1b => self.waiting_for_st = true,
                    0x9c => self.reply(screen),
                    _ => self.query = Query::None, // CAN or SUB
                }
            }
            data = &data[n..];
        }
    }

    fn reply(&mut self, screen: &Screen) {
        let reply = if std::mem::take(&mut self.query) == Query::Sgr {
            sgr_report(&screen.term.grid().cursor.template)
        } else {
            "\x1bP0$r\x1b\\".to_owned()
        };
        screen.events.send_event(Event::PtyWrite(reply));
    }
}

fn sgr_report(cell: &Cell) -> String {
    let mut out = String::from("\x1bP1$r0");
    for (flag, sgr) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::UNDERLINE, "4"),
        (Flags::DOUBLE_UNDERLINE, "4:2"),
        (Flags::UNDERCURL, "4:3"),
        (Flags::DOTTED_UNDERLINE, "4:4"),
        (Flags::DASHED_UNDERLINE, "4:5"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
    ] {
        if cell.flags.contains(flag) {
            out.push(';');
            out.push_str(sgr);
        }
    }
    for (code, color) in [
        (38, Some(cell.fg)),
        (48, Some(cell.bg)),
        (58, cell.underline_color()),
    ] {
        match color {
            Some(Color::Spec(rgb)) => {
                write!(out, ";{code}:2::{}:{}:{}", rgb.r, rgb.g, rgb.b).unwrap()
            }
            Some(Color::Indexed(i)) => write!(out, ";{code}:5:{i}").unwrap(),
            Some(Color::Named(n)) if (n as usize) < NamedColor::Foreground as usize => {
                write!(out, ";{code}:5:{}", n as usize).unwrap()
            }
            _ => (),
        }
    }
    out.push_str("m\x1b\\");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;
    use std::sync::mpsc;

    #[test]
    fn reports_current_attributes_at_query_boundary_across_pty_reads() {
        let output = b"\x1b[1;4:3;38;5;200;58:2::1:2:3m\x1bP$qm\x1b\\\x1b[0m\x1bP$qm\x1b\\\x1bP$qz\x1b\\\x1bP$qm\x18";
        for size in [1, 7, output.len()] {
            let mut screen = Screen::new(Size::new(10, 2).unwrap());
            let mut parser = Processor::new();
            let mut controls = ControlStrings::default();
            let (tx, rx) = mpsc::channel();
            for chunk in output.chunks(size) {
                controls.advance(&mut parser, &mut screen, chunk);
            }
            screen.handle_events(&tx);
            assert_eq!(
                rx.try_iter().collect::<Vec<_>>(),
                [
                    b"\x1bP1$r0;1;4:3;38:5:200;58:2::1:2:3m\x1b\\".to_vec(),
                    b"\x1bP1$r0m\x1b\\".to_vec(),
                    b"\x1bP0$r\x1b\\".to_vec(),
                ]
            );
        }
    }
}
