//! Local pipe between an attachment and its browser process. Page numbers
//! are attachment-local generations and are never reused after closing.
pub mod input;
pub use input::Input;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};

pub const MAX_DOCUMENT: usize = 4 * 1024 * 1024;
pub const MAX_PIXELS: usize = 16 * 1024 * 1024;
pub const MAX_PAGES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub fn bytes(self) -> io::Result<usize> {
        let n = u64::from(self.width) * u64::from(self.height);
        if n == 0 || n > MAX_PIXELS as u64 || self.width > 16384 || self.height > 16384 {
            return Err(invalid());
        }
        Ok(n as usize * 4)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Command {
    Open {
        size: Size,
        svg: bool,
        #[serde(default)]
        shared: bool,
    },
    Software,
    Repaint,
    Resize(Size),
    Visible(bool),
    Focus(bool),
    Input(Input),
    Close,
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Paint(Size),
    Shared(Size, TextureId),
    /// The shared texture was still held by the other side. Not a failure.
    Busy,
    Unavailable(String),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Repaint,
    Software,
}

/// When to give up on GPU sharing. Rebuilding the page in software loses its
/// JavaScript state, so only repeated real failures count. A frame that found
/// the texture busy (for example while the GPU is loaded by another program)
/// is retried without counting, unless that lasts about five seconds.
#[derive(Debug, Default)]
pub struct PaintRecovery {
    failures: u8,
    busy: u16,
}

impl PaintRecovery {
    const FAILURES: u8 = 3;
    // Each busy reply follows an 8 ms wait in the browser process.
    const BUSY: u16 = 600;

    pub fn failed(&mut self) -> Recovery {
        self.failures = self.failures.saturating_add(1);
        if self.failures > Self::FAILURES {
            Recovery::Software
        } else {
            Recovery::Repaint
        }
    }

    pub fn busy(&mut self) -> Recovery {
        self.busy = self.busy.saturating_add(1);
        if self.busy > Self::BUSY {
            Recovery::Software
        } else {
            Recovery::Repaint
        }
    }

    pub fn painted(&mut self) {
        *self = Self::default();
    }

    /// A repaint is outstanding, so the last shared texture may be stale.
    pub fn pending(&self) -> bool {
        self.failures != 0 || self.busy != 0
    }
}

/// The local DXGI namespace only. Neither raw handles nor arbitrary object
/// names cross the browser pipe.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextureId(pub [u8; 16]);
impl TextureId {
    pub fn name(self) -> String {
        format!("laztty-cef-{:032x}", u128::from_be_bytes(self.0))
    }
}

pub fn send<W: Write, H: Serialize>(
    mut output: W,
    id: u64,
    header: &H,
    data: &[u8],
) -> io::Result<()> {
    let encoded = serde_json::to_vec(&(id, header, data.len()))?;
    let n = u16::try_from(encoded.len()).map_err(|_| invalid())?;
    output.write_all(&n.to_le_bytes())?;
    output.write_all(&encoded)?;
    output.write_all(data)?;
    output.flush()
}

pub fn read_command(input: impl Read) -> io::Result<(u64, Command, Vec<u8>)> {
    receive(input, |cmd, n| match cmd {
        Command::Open { size, .. } => size.bytes().is_ok() && n <= MAX_DOCUMENT,
        Command::Resize(size) => size.bytes().is_ok() && n == 0,
        _ => n == 0,
    })
}

pub fn read_reply(input: impl Read) -> io::Result<(u64, Reply, Vec<u8>)> {
    receive(input, |reply, n| match reply {
        Reply::Paint(size) => size.bytes().ok() == Some(n),
        Reply::Shared(size, _) => size.bytes().is_ok() && n == 0,
        Reply::Busy | Reply::Failed(_) | Reply::Unavailable(_) => n == 0,
    })
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid browser frame")
}
fn receive<H: DeserializeOwned>(
    mut input: impl Read,
    valid: impl FnOnce(&H, usize) -> bool,
) -> io::Result<(u64, H, Vec<u8>)> {
    let mut prefix = [0; 2];
    input.read_exact(&mut prefix)?;
    let mut header = vec![0; usize::from(u16::from_le_bytes(prefix))];
    input.read_exact(&mut header)?;
    let (id, h, n) = serde_json::from_slice(&header)?;
    if !valid(&h, n) {
        return Err(invalid());
    }
    let mut body = vec![0; n];
    input.read_exact(&mut body)?;
    Ok((id, h, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_frames_only_carry_a_bounded_size_and_opaque_id() {
        let token = TextureId([0x7a; 16]);
        let size = Size {
            width: 1920,
            height: 1080,
        };
        let mut frame = Vec::new();
        send(&mut frame, 7, &Reply::Shared(size, token), &[]).unwrap();
        let (page, reply, body) = read_reply(&frame[..]).unwrap();
        assert_eq!(page, 7);
        assert!(body.is_empty());
        assert!(matches!(reply,Reply::Shared(s,t) if s==size && t==token));
        assert_eq!(token.name(), format!("laztty-cef-{}", "7a".repeat(16)));
        for (size, body) in [(size, &[1_u8][..]), (Size { width: 0, ..size }, &[][..])] {
            frame.clear();
            send(&mut frame, 7, &Reply::Shared(size, token), body).unwrap();
            assert!(read_reply(&frame[..]).is_err());
        }
    }
    #[test]
    fn only_repeated_failures_or_a_long_busy_streak_fall_back_to_software() {
        let mut r = PaintRecovery::default();
        assert!(!r.pending());
        for _ in 0..3 {
            assert_eq!(r.failed(), Recovery::Repaint);
            assert!(r.pending());
        }
        assert_eq!(r.failed(), Recovery::Software);

        // Busy frames never count toward failures, and a paint resets both.
        let mut r = PaintRecovery::default();
        for _ in 0..3 {
            assert_eq!(r.failed(), Recovery::Repaint);
        }
        for _ in 0..600 {
            assert_eq!(r.busy(), Recovery::Repaint);
        }
        assert!(r.pending());
        r.painted();
        assert!(!r.pending());
        for _ in 0..3 {
            assert_eq!(r.failed(), Recovery::Repaint);
        }
        r.painted();
        for _ in 0..600 {
            assert_eq!(r.busy(), Recovery::Repaint);
        }
        assert_eq!(r.busy(), Recovery::Software);

        let mut r = PaintRecovery::default();
        assert_eq!(r.busy(), Recovery::Repaint);
        assert!(r.pending());
        r.painted();
        assert!(!r.pending());
    }

    #[test]
    fn busy_reply_carries_no_payload() {
        let mut data = vec![];
        send(&mut data, 4, &Reply::Busy, &[]).unwrap();
        assert!(matches!(read_reply(&data[..]), Ok((4, Reply::Busy, _))));
        let mut data = vec![];
        send(&mut data, 4, &Reply::Busy, &[0]).unwrap();
        assert!(read_reply(&data[..]).is_err());
    }

    #[test]
    fn page_boundaries_survive_arbitrary_bytes_and_reject_invalid_sizes() {
        let mut stream = vec![];
        let size = Size {
            width: 2,
            height: 1,
        };
        send(
            &mut stream,
            1,
            &Command::Open {
                size,
                svg: false,
                shared: true,
            },
            b"hi\n\0",
        )
        .unwrap();
        send(&mut stream, 2, &Command::Close, &[]).unwrap();
        let mut bytes = &stream[..];
        assert_eq!(read_command(&mut bytes).unwrap().2, b"hi\n\0");
        assert!(matches!(read_command(bytes), Ok((2, Command::Close, _))));
        for bad in [
            size,
            Size {
                width: 0,
                height: 1,
            },
            Size {
                width: u32::MAX,
                height: u32::MAX,
            },
        ] {
            let mut data = vec![];
            send(&mut data, 3, &Reply::Paint(bad), &[0; 4]).unwrap();
            assert!(read_reply(&data[..]).is_err());
        }
    }
}
