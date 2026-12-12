#![forbid(unsafe_code)]

/// Maximum raw parameter bytes captured for a single `CSI > ... SP q` sequence.
const MAX_CSI_BYTES: usize = 64 * 1024;

/// Narrow streaming capture of `CSI > <params> SP q` parameter bytes.
/// Runs alongside `vte::Parser` so sequences with >32 parameters (Neovim emits
/// up to 256 parameters per command) are preserved losslessly across arbitrary
/// PTY chunk boundaries.
#[derive(Default)]
pub(crate) struct CsiCapture {
    state: CaptureState,
    params: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum CaptureState {
    #[default]
    Idle,
    Esc,
    CsiStart,
    CsiParams,
    CsiSpace,
    Ready,
    Overflow,
}

impl CsiCapture {
    pub(crate) fn is_idle(&self) -> bool {
        self.state == CaptureState::Idle
    }

    pub(crate) fn reset(&mut self) {
        self.state = CaptureState::Idle;
        self.params.clear();
    }

    pub(crate) fn take_ready(&mut self) -> Option<Vec<u8>> {
        if self.state == CaptureState::Ready {
            self.state = CaptureState::Idle;
            Some(std::mem::take(&mut self.params))
        } else {
            self.reset();
            None
        }
    }

    pub(crate) fn advance(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.is_idle() {
                // Only ESC can start this capture. Most CSI sequences can
                // return to idle immediately when their first byte is known.
                let Some(escape) = bytes.iter().position(|&byte| byte == 0x1b) else {
                    return;
                };
                bytes = &bytes[escape..];
                if let [0x1b, b'[', first, rest @ ..] = bytes
                    && *first != b'>'
                    && *first != 0x1b
                    && !is_ignored_in_csi(*first)
                {
                    bytes = rest;
                    continue;
                }
            }
            let (&byte, rest) = bytes.split_first().unwrap();
            bytes = rest;
            if byte == 0x1b {
                self.state = CaptureState::Esc;
                self.params.clear();
                continue;
            }
            if is_ignored_in_csi(byte) && self.state != CaptureState::Idle {
                continue;
            }
            match self.state {
                CaptureState::Idle | CaptureState::Ready => {
                    self.state = CaptureState::Idle;
                    self.params.clear();
                }
                CaptureState::Esc => {
                    self.state = if byte == b'[' {
                        CaptureState::CsiStart
                    } else {
                        CaptureState::Idle
                    };
                }
                CaptureState::CsiStart => {
                    if byte == b'>' {
                        self.state = CaptureState::CsiParams;
                        self.params.clear();
                    } else {
                        self.state = CaptureState::Idle;
                    }
                }
                CaptureState::CsiParams => match byte {
                    b'0'..=b'9' | b':' | b';' => {
                        if self.params.len() < MAX_CSI_BYTES {
                            self.params.push(byte);
                        } else {
                            self.state = CaptureState::Overflow;
                            self.params.clear();
                        }
                    }
                    b' ' => self.state = CaptureState::CsiSpace,
                    _ => {
                        self.state = CaptureState::Idle;
                        self.params.clear();
                    }
                },
                CaptureState::CsiSpace => {
                    if byte == b'q' {
                        self.state = CaptureState::Ready;
                    } else {
                        self.state = CaptureState::Idle;
                        self.params.clear();
                    }
                }
                CaptureState::Overflow => match byte {
                    b'0'..=b'9' | b':' | b';' | b' ' => {}
                    _ => self.state = CaptureState::Idle,
                },
            }
        }
    }
}

fn is_ignored_in_csi(byte: u8) -> bool {
    matches!(byte, 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f)
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn captures_the_same_csi_across_byte_boundaries() {
        type CaptureCase = (&'static [u8], bool, Option<&'static [u8]>);
        let cases: &[CaptureCase] = &[
            (b"plain\x1b[31mcolored\x1b[0m", true, None),
            (b"\x1b[31mcolored\x1b[>6;2:3 q", false, Some(b"6;2:3")),
            (b"\x1b[\x00>\x7f6;\x072:3 q", false, Some(b"6;2:3")),
            (b"\x1b[\x1b[>6;2:3 q", false, Some(b"6;2:3")),
            (b"\x1b[>\x1a6 q", true, None),
            (b"\x1b[0mplain\x1b[", false, None),
            (b"\x1b[>6;2:3 qplain", true, None),
        ];
        for &(bytes, idle, params) in cases {
            for split in 0..=bytes.len() {
                let mut capture = CsiCapture::default();
                capture.advance(&bytes[..split]);
                capture.advance(&bytes[split..]);
                assert_eq!(capture.is_idle(), idle, "{bytes:?} at {split}");
                assert_eq!(
                    capture.take_ready().as_deref(),
                    params,
                    "{bytes:?} at {split}"
                );
            }
        }
    }
}
