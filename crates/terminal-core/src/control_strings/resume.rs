use super::{ControlStrings, Screen};

const PREFIX: &[u8] = b"\x1b]7577;";
const MAX_BODY: usize = 8192 - PREFIX.len() - 1; // BEL. ST costs one more byte.

#[derive(Default)]
pub(super) enum Capture {
    #[default]
    Idle,
    Prefix(usize),
    // None discards an oversized report through its terminator.
    Body(Option<Vec<u8>>),
    Escape(Option<Vec<u8>>),
}

impl ControlStrings {
    /// Only intercept at native VT ground. Keep both parsers at ground while
    /// capturing: vte removes C0 bytes and buffers the entire OSC before dispatch.
    pub(crate) fn advance(&mut self, screen: &mut Screen, mut data: &[u8]) -> bool {
        let mut changed = false;
        while !data.is_empty() {
            match &mut self.resume {
                Capture::Idle => {
                    let n = next_candidate(data);
                    changed |= self.advance_vt(screen, &data[..n]);
                    data = &data[n..];
                    if data.is_empty() {
                        break;
                    }
                    if screen.ghostty.at_ground() && self.waiting_for_st.is_none() {
                        self.resume = Capture::Prefix(1);
                    } else {
                        changed |= self.advance_vt(screen, &data[..1]);
                    }
                    data = &data[1..];
                }
                Capture::Prefix(matched) => {
                    if *matched == 1 && data[0] == 0x1b {
                        // A second ESC restarts the command, including across reads.
                        data = &data[1..];
                    } else if data[0] == PREFIX[*matched] {
                        data = &data[1..];
                        *matched += 1;
                        if *matched == PREFIX.len() {
                            self.resume = Capture::Body(Some(Vec::new()));
                        }
                    } else {
                        let prefix = &PREFIX[..*matched];
                        self.resume = Capture::Idle;
                        changed |= self.advance_vt(screen, prefix);
                    }
                }
                Capture::Body(body) => {
                    let n = data
                        .iter()
                        .position(|b| matches!(b, 7 | 0x18 | 0x1a | 0x1b))
                        .unwrap_or(data.len());
                    if let Some(bytes) = body {
                        if bytes.len() + n <= MAX_BODY {
                            bytes.extend_from_slice(&data[..n]);
                        } else {
                            *body = None;
                        }
                    }
                    let Some((&end, rest)) = data[n..].split_first() else {
                        break;
                    };
                    data = rest;
                    if end == 0x1b {
                        self.resume = Capture::Escape(body.take());
                        continue;
                    }
                    if end == 7
                        && let Some(bytes) = body.take()
                    {
                        screen.collect_native_events();
                        screen.program_resume_reports.push(bytes);
                    }
                    self.resume = Capture::Idle;
                }
                Capture::Escape(body) => {
                    if data[0] == b'\\' {
                        if let Some(bytes) = body.take()
                            && bytes.len() < MAX_BODY
                        {
                            screen.collect_native_events();
                            screen.program_resume_reports.push(bytes);
                        }
                        data = &data[1..];
                        self.resume = Capture::Idle;
                    } else {
                        // An incomplete ST gives ESC back to the next command.
                        self.resume = Capture::Prefix(1);
                    }
                }
            }
        }
        changed
    }
}

// Keep ordinary VT traffic batched, including other OSCs and CSI-heavy output.
fn next_candidate(data: &[u8]) -> usize {
    if !data.contains(&0x1b) {
        return data.len();
    }
    let mut start = 0;
    while let Some(offset) = data[start..].iter().position(|&b| b == 0x1b) {
        let i = start + offset;
        let len = PREFIX.len().min(data.len() - i);
        if data[i..i + len] == PREFIX[..len] || data.get(i + 1) == Some(&0x1b) {
            return i;
        }
        start = i + 1;
    }
    data.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    fn setup() -> (ControlStrings, Screen) {
        (
            ControlStrings::default(),
            Screen::new(Size::new(30, 3).unwrap()).unwrap(),
        )
    }

    #[test]
    fn split_escape_preserves_an_ordinary_cursor_query() {
        let (_, mut screen) = setup();
        screen.write_output(b"\x1b");
        screen.write_output(b"[6n");
        assert_eq!(screen.take_replies(), [b"\x1b[1;1R".to_vec()]);
    }

    #[test]
    fn reports_exact_bytes_only_after_the_full_terminator() {
        let raw = b"a;\x00\n\x7f\xff;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;";
        for end in [b"\x07".as_slice(), b"\x1b\\"] {
            let frame = [PREFIX, raw, end].concat();
            for split in 0..frame.len() {
                let (mut controls, mut screen) = setup();
                controls.advance(&mut screen, &frame[..split]);
                assert!(screen.program_resume_reports.is_empty());
                controls.advance(&mut screen, &frame[split..]);
                assert_eq!(
                    screen.program_resume_reports,
                    [raw.as_slice()],
                    "split {split}"
                );
                assert!(screen.take_replies().is_empty());
            }
        }
    }

    #[test]
    fn cancellation_preserves_following_text_commands_and_reports() {
        let stream = b"A\x1b]7577;cancel\x18B\x1b]7577;sub\x1aC\x1b]7577;bad\x1b[0mD\
            \x1b]7577;bad\x1b]7501;state=working\x07\x1b]7577;?\x07\x1b]7577;last\x1b\\";
        for n in [1, stream.len()] {
            let (mut controls, mut screen) = setup();
            for chunk in stream.chunks(n) {
                controls.advance(&mut screen, chunk);
            }
            assert_eq!(screen.program_resume_reports, [b"?".as_slice(), b"last"]);
            assert_eq!(screen.program_status.summary().as_deref(), Some("Working"));
            assert!(screen.take_replies().is_empty());
            assert_eq!(screen.ghostty.native().cursor_position(), (4, 0));
        }
    }

    #[test]
    fn repeated_escape_starts_a_fresh_command() {
        let stream = b"\x1b\x1b]7577;ok\x07\x1b\x1b[6n";
        for split in 0..=stream.len() {
            let (mut controls, mut screen) = setup();
            controls.advance(&mut screen, &stream[..split]);
            controls.advance(&mut screen, &stream[split..]);
            assert_eq!(screen.program_resume_reports, [b"ok"], "split {split}");
            assert_eq!(screen.take_replies(), [b"\x1b[1;1R".to_vec()]);
        }
    }

    #[test]
    fn embedded_and_partial_prefixes_cannot_start_a_report() {
        for lead in [b"\x1bPq".as_slice(), b"\x1b_", b"\x1b]2;"] {
            let stream = [
                lead,
                b"\x1b]7577;fake\x1b\\]7577;fragment\x07\x1b]75\x0077;bad\x07\x1b]7577;ok\x07",
            ]
            .concat();
            for n in [1, stream.len()] {
                let (mut controls, mut screen) = setup();
                for chunk in stream.chunks(n) {
                    controls.advance(&mut screen, chunk);
                }
                assert_eq!(screen.program_resume_reports, [b"ok"], "{lead:?} chunk {n}");
            }
        }
    }

    #[test]
    fn counts_both_framing_ends_and_discards_huge_unterminated_input() {
        for end in [b"\x07".as_slice(), b"\x1b\\"] {
            let (mut controls, mut screen) = setup();
            let limit = 8192 - PREFIX.len() - end.len();
            let body = vec![b'x'; limit];
            controls.advance(&mut screen, &[PREFIX, &body, end].concat());
            assert_eq!(screen.program_resume_reports.pop(), Some(body.clone()));
            controls.advance(&mut screen, &[PREFIX, &body, b"x", end].concat());
            assert!(screen.program_resume_reports.is_empty());
            controls.advance(&mut screen, PREFIX);
            for _ in 0..256 {
                controls.advance(&mut screen, &[b'x'; 8192]);
                assert!(matches!(controls.resume, Capture::Body(None)));
                assert!(screen.ghostty.at_ground());
            }
            controls.advance(&mut screen, &[end, b"X\x1b]7577;next\x07"].concat());
            assert_eq!(screen.program_resume_reports, [b"next"]);
            assert_eq!(screen.ghostty.native().cursor_position(), (1, 0));
        }
    }
}
