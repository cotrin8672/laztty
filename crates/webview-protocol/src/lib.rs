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
    Unavailable(String),
    Failed(String),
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
        Reply::Failed(_) | Reply::Unavailable(_) => n == 0,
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
