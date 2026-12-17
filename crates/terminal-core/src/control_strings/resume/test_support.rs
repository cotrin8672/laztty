//! Bounded OSC 7577 streams with independent expectations for reports and VT output.
use super::{Capture, ControlStrings, MAX_BODY, Screen};
use crate::{Cell, Size};
use std::sync::Arc;

const RESUME: &[u8] = b"\x1b]7577;";
const BEL: &[u8] = b"\x07";
const ST: &[u8] = b"\x1b\\";
const MAX_OPERATIONS: usize = 16;
const VT: [&[u8]; 7] = [
    b"Z",
    "前e\u{301}".as_bytes(),
    b"\x1b[31m",
    b"\x1b[0m",
    b"\x1b[6n",
    b"\x1b]7501;state=working\x07",
    b"\x1b]2;test title\x1b\\",
];

#[derive(Default)]
struct Stream {
    wire: Vec<u8>,
    vt: Vec<u8>,
    reports: Vec<Vec<u8>>,
    cuts: Vec<usize>,
}

impl Stream {
    fn passthrough(&mut self, bytes: &[u8]) {
        self.wire.extend_from_slice(bytes);
        self.vt.extend_from_slice(bytes);
    }

    fn report(&mut self, body: &[u8], end: &[u8]) {
        self.wire.extend_from_slice(RESUME);
        self.wire.extend_from_slice(body);
        self.wire.extend_from_slice(end);
        self.reports.push(body.to_vec());
    }

    fn operation(&mut self, [opcode, cut, data]: [u8; 3]) {
        let start = self.wire.len();
        // Keep payloads opaque, including NUL and invalid UTF-8, while choosing
        // framing bytes separately so the expected report is unambiguous.
        let payload = [data, data.rotate_left(3), data ^ 0xff].map(|byte| match byte {
            7 | 0x18 | 0x1a | 0x1b => b':',
            byte => byte,
        });
        let payload = &payload[..usize::from(data) % (payload.len() + 1)];
        match usize::from(opcode) % 12 {
            op @ 0..=6 => self.passthrough(VT[op]),
            7 => self.report(payload, BEL),
            8 => self.report(payload, ST),
            9 => {
                self.wire.extend_from_slice(RESUME);
                self.wire.extend_from_slice(payload);
                self.wire.push(if data % 2 == 0 { 0x18 } else { 0x1a });
            }
            10 => {
                self.wire.extend_from_slice(b"\x1b]75");
                self.report(payload, ST);
            }
            _ => {
                self.wire.extend_from_slice(RESUME);
                self.wire.extend_from_slice(payload);
                // The ESC that doesn't finish ST starts a normal cursor query.
                self.passthrough(b"\x1b[6n");
            }
        }
        // One optional read boundary in each operation. No cut joins adjacent
        // operations; the all-single-byte run below covers every byte boundary.
        if let Some(offset) = cut.checked_sub(1) {
            self.cuts
                .push(start + 1 + usize::from(offset) % (self.wire.len() - start));
        }
    }

    fn finish_and_check(mut self) {
        // Each generated operation has returned to ground, including the
        // cancelled reports. Check that normal input and reports still work.
        self.passthrough(b"!\x1b[6n");
        self.report(b"next", BEL);
        let mut expected = observe(&self.vt, []);
        assert!(expected.reports.is_empty());
        expected.reports = self.reports;
        check(observe(&self.wire, []), &expected, "whole");
        check(
            observe(&self.wire, self.cuts.iter().copied()),
            &expected,
            "partitioned",
        );
        check(
            observe(&self.wire, 1..self.wire.len()),
            &expected,
            "bytewise",
        );
    }
}

struct Observation {
    cells: Arc<Vec<Cell>>,
    cursor: (u16, u16),
    title: String,
    status: Option<String>,
    reports: Vec<Vec<u8>>,
    replies: Vec<Vec<u8>>,
}

fn observe(wire: &[u8], cuts: impl IntoIterator<Item = usize>) -> Observation {
    let mut screen = Screen::new(Size::new(24, 6).unwrap()).unwrap();
    let mut controls = ControlStrings::default();
    let mut replies = Vec::new();
    let mut start = 0;
    for end in cuts.into_iter().chain([wire.len()]) {
        controls.advance(&mut screen, &wire[start..end]);
        // The real PTY worker drains side effects after each read.
        replies.extend(screen.take_replies());
        if let Capture::Body(Some(body)) | Capture::Escape(Some(body)) = &controls.resume {
            assert!(body.len() <= MAX_BODY, "retained too much resume data");
        }
        start = end;
    }
    let frame = screen.frame_with_overscan_and_clear_hold(false, false);
    Observation {
        cells: frame.cells,
        cursor: screen.ghostty.native().cursor_position(),
        title: screen.title,
        status: screen.program_status.summary(),
        reports: screen.program_resume_reports,
        replies,
    }
}

fn check(found: Observation, expected: &Observation, read: &str) {
    assert_eq!(found.reports, expected.reports, "{read}: resume reports");
    assert_eq!(found.replies, expected.replies, "{read}: PTY replies");
    assert_eq!(found.cursor, expected.cursor, "{read}: cursor");
    assert_eq!(found.title, expected.title, "{read}: title");
    assert_eq!(found.status, expected.status, "{read}: program status");
    assert_eq!(found.cells.len(), expected.cells.len(), "{read}: grid size");
    for (index, (found, expected)) in found.cells.iter().zip(expected.cells.iter()).enumerate() {
        assert_eq!(found, expected, "{read}: cell {index}");
    }
}

/// Exercise a bounded mix of OSC 7577 reports, interleaved VT and read boundaries.
pub fn check_resume_stream(input: &[u8]) {
    let mut stream = Stream::default();
    for operation in input.as_chunks::<3>().0.iter().take(MAX_OPERATIONS) {
        stream.operation(*operation);
    }
    stream.finish_and_check();
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn mixed_resume_stream_preserves_reports_and_vt(
            input in proptest::collection::vec(any::<[u8; 3]>(), 1..=MAX_OPERATIONS),
        ) {
            check_resume_stream(input.as_flattened());
        }
    }

    #[test]
    fn resumed_reads_count_both_terminators_in_the_wire_limit() {
        let mut expected = observe(b"!\x1b[6n", []);
        assert_eq!(expected.cursor, (1, 0));
        assert_eq!(expected.cells[0].text, "!");
        assert_eq!(expected.replies, [b"\x1b[1;2R"]);
        // These are the protocol limits, independent of the parser's cap.
        for (end, max) in [(BEL, 8184), (ST, 8183)] {
            for len in max - 1..=max + 1 {
                let body = vec![b'x'; len];
                let wire = [RESUME, &body, end, b"!\x1b[6n\x1b]7577;next\x07"].concat();
                expected.reports = if len <= max {
                    vec![body, b"next".to_vec()]
                } else {
                    vec![b"next".to_vec()]
                };
                let end_start = RESUME.len() + len;
                let cuts = [1, 4, end_start / 2, end_start, end_start + 1];
                check(
                    observe(&wire, cuts),
                    &expected,
                    &format!("terminator {end:?}, body {len}"),
                );
            }
        }
    }
}
