use anyhow::{Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, BufRead, Read, Write};

// A window submission includes a 4-byte header; a streamed view groups
// logical chunk headers and data across submissions instead.
pub(super) const SUBMISSION_BYTES: usize = 64 << 10;
pub(super) const LIMIT: usize = 64 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WireCodec {
    #[default]
    Json,
    Binary,
}

impl WireCodec {
    pub(super) fn encode(self, writer: &mut impl Write, value: &impl Serialize) -> Result<()> {
        match self {
            Self::Json => serde_json::to_writer(writer, value)?,
            Self::Binary => ciborium::into_writer(value, writer)?,
        }
        Ok(())
    }

    // Keep the slice fast path for ordinary messages and assembled packets.
    pub(super) fn decode_slice<T: DeserializeOwned>(self, mut bytes: &[u8]) -> Result<T> {
        match self {
            Self::Json => Ok(serde_json::from_slice(bytes)?),
            Self::Binary => decode_binary(&mut bytes, "trailing bytes in binary session message"),
        }
    }

    pub(super) fn decode_view<T: DeserializeOwned>(self, mut chunks: impl BufRead) -> Result<T> {
        match self {
            Self::Json => Ok(serde_json::from_reader(chunks)?),
            Self::Binary => decode_binary(&mut chunks, "trailing bytes in binary session view"),
        }
    }
}

// CBOR accepts a sequence of objects, but each laztty envelope permits only
// one. On a streamed view this final read must also consume its terminator.
fn decode_binary<T: DeserializeOwned>(
    input: &mut impl BufRead,
    trailing: &'static str,
) -> Result<T> {
    let value = ciborium::from_reader(&mut *input)?;
    ensure!(input.fill_buf()?.is_empty(), trailing);
    Ok(value)
}

pub fn read<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T> {
    read_with(reader, WireCodec::Json)
}

pub fn read_with<T: DeserializeOwned>(reader: &mut impl Read, codec: WireCodec) -> Result<T> {
    let size = read_length(reader)?;
    read_body_with(reader, size, codec)
}

pub(super) fn read_length(reader: &mut impl Read) -> io::Result<usize> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    Ok(u32::from_le_bytes(header) as usize)
}

pub(super) fn read_body_with<T: DeserializeOwned>(
    reader: &mut impl Read,
    size: usize,
    codec: WireCodec,
) -> Result<T> {
    ensure!(
        (1..=LIMIT).contains(&size),
        "invalid session message length"
    );
    let mut body = vec![0; size];
    reader.read_exact(&mut body)?;
    codec.decode_slice(&body)
}

pub fn write<T: Serialize>(writer: &mut impl Write, message: &T) -> Result<()> {
    write_with(writer, message, WireCodec::Json)
}

pub fn write_with<T: Serialize>(
    writer: &mut impl Write,
    message: &T,
    codec: WireCodec,
) -> Result<()> {
    let mut body = LimitedBody::default();
    codec.encode(&mut body, message)?;
    write_body(writer, &body.bytes)
}

pub(super) fn write_body(writer: &mut impl Write, body: &[u8]) -> Result<()> {
    writer.write_all(&(body.len() as u32).to_le_bytes())?;
    writer.write_all(body)?;
    writer.flush()?;
    Ok(())
}

#[derive(Default)]
pub(super) struct LimitedBody {
    pub(super) bytes: Vec<u8>,
    pub(super) exceeded_limit: bool,
}

impl Write for LimitedBody {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > LIMIT - self.bytes.len() {
            self.exceeded_limit = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session message exceeds size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
