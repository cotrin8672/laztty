use super::{LIMIT, LimitedBody, Reply, WireCodec, read_body_with, read_length, write, write_body};
use anyhow::{Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, BufReader, BufWriter, Read, Write};

const CHUNK_BYTES: usize = 64 << 10;
const VIEW_LIMIT: usize = LIMIT + (laztty_core::MAX_FRAME_IMAGE_BYTES * 4).div_ceil(3);
const BINARY_VIEW_LIMIT: usize = LIMIT + laztty_core::MAX_FRAME_IMAGE_BYTES;

pub(super) fn view_limit(codec: WireCodec) -> usize {
    match codec {
        WireCodec::Json => VIEW_LIMIT,
        WireCodec::Binary => BINARY_VIEW_LIMIT,
    }
}

#[cfg(test)]
pub fn read_view<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T> {
    read_view_with(reader, WireCodec::Json)
}

pub fn read_view_with<T: DeserializeOwned>(reader: &mut impl Read, codec: WireCodec) -> Result<T> {
    let size = read_length(reader)?;
    if size != 0 {
        return read_body_with(reader, size, codec);
    }
    let chunks = ChunkReader {
        reader,
        budget: view_limit(codec),
        chunk_remaining: 0,
        finished: false,
    };
    let mut buffered = BufReader::with_capacity(CHUNK_BYTES, chunks);
    match codec {
        WireCodec::Json => Ok(serde_json::from_reader(buffered)?),
        WireCodec::Binary => {
            let value = ciborium::from_reader(&mut buffered)?;
            let mut trailing = [0u8; 1];
            ensure!(
                buffered.read(&mut trailing)? == 0,
                "trailing bytes in binary session view"
            );
            Ok(value)
        }
    }
}

#[cfg(test)]
pub fn write_view<T: Serialize>(writer: &mut impl Write, message: &T) -> Result<()> {
    write_view_with(writer, message, WireCodec::Json)
}

pub fn write_view_with<T: Serialize>(
    writer: &mut impl Write,
    message: &T,
    codec: WireCodec,
) -> Result<()> {
    let chunks = ChunkWriter {
        writer,
        budget: view_limit(codec),
        packet: None,
    };
    let mut body = BufWriter::with_capacity(CHUNK_BYTES, chunks);
    let serialized = match codec {
        WireCodec::Json => serde_json::to_writer(&mut body, message).map_err(anyhow::Error::from),
        WireCodec::Binary => ciborium::into_writer(message, &mut body).map_err(anyhow::Error::from),
    };
    // A failed transport write may already have emitted a packet prefix.
    // Take the buffer without retrying it on drop.
    let (mut chunks, bytes) = body.into_parts();
    serialized?;
    let bytes = bytes?;
    if chunks.packet.is_none() {
        return write_body(chunks.writer, &bytes);
    }
    chunks.write_all(&bytes)?;
    chunks.finish()
}

pub fn write_legacy_view<T: Serialize>(
    writer: &mut impl Write,
    mut message: T,
    view: fn(&mut T) -> &mut Reply,
) -> Result<()> {
    // Each group of three bytes needs four base64 bytes in the v1 envelope.
    omit_excess_images(view(&mut message), LIMIT / 4 * 3);
    let mut body = LimitedBody::default();
    match serde_json::to_writer(&mut body, &message) {
        Ok(()) => write_body(writer, &body.bytes),
        Err(_) if body.exceeded_limit && omit_excess_images(view(&mut message), 0) => {
            // Text and placement metadata also use the envelope. The body
            // was only buffered so the retry can send a complete text view.
            drop(body);
            write(writer, &message)
        }
        Err(error) => Err(error.into()),
    }
}

fn omit_excess_images(reply: &mut Reply, mut budget: usize) -> bool {
    let Reply::Snapshot(snapshot) = reply else {
        return false;
    };
    let mut omitted = false;
    for pane in &mut snapshot.panes {
        let bytes = pane.frame.image_byte_count();
        if bytes <= budget {
            budget -= bytes;
        } else {
            pane.frame.omit_images();
            omitted = true;
        }
    }
    omitted
}

// A zero length starts a chunked view. Its nonempty chunks are length
// prefixed, and a second zero length terminates the view.
struct ChunkWriter<'a, W> {
    writer: &'a mut W,
    budget: usize,
    packet: Option<Vec<u8>>,
}

impl<W: Write> ChunkWriter<'_, W> {
    fn finish(mut self) -> Result<()> {
        let packet = self.packet.as_mut().expect("a chunked view has started");
        append_packet(self.writer, packet, &0u32.to_le_bytes())?;
        self.flush()?;
        Ok(())
    }
}

// Group framing bytes and payload across chunk boundaries while keeping each
// transport write within the named pipe's 64 KiB submission limit.
fn append_packet(
    writer: &mut impl Write,
    packet: &mut Vec<u8>,
    mut bytes: &[u8],
) -> io::Result<()> {
    while !bytes.is_empty() {
        let (part, tail) = bytes.split_at(bytes.len().min(CHUNK_BYTES - packet.len()));
        packet.extend_from_slice(part);
        if packet.len() == CHUNK_BYTES {
            writer.write_all(packet)?;
            packet.clear();
        }
        bytes = tail;
    }
    Ok(())
}

impl<W: Write> Write for ChunkWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let len = bytes.len().min(CHUNK_BYTES);
        if len == 0 {
            return Ok(0);
        }
        if len > self.budget {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session view exceeds size limit",
            ));
        }
        let packet = self.packet.get_or_insert_with(|| {
            let mut packet = Vec::with_capacity(CHUNK_BYTES);
            packet.extend_from_slice(&0u32.to_le_bytes());
            packet
        });
        append_packet(self.writer, packet, &(len as u32).to_le_bytes())?;
        append_packet(self.writer, packet, &bytes[..len])?;
        self.budget -= len;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(packet) = &mut self.packet {
            self.writer.write_all(packet)?;
            packet.clear();
        }
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests;

struct ChunkReader<'a, R> {
    reader: &'a mut R,
    budget: usize,
    chunk_remaining: usize,
    finished: bool,
}

impl<R: Read> Read for ChunkReader<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.finished {
            return Ok(0);
        }
        if self.chunk_remaining == 0 {
            let len = read_length(self.reader)?;
            if len == 0 {
                self.finished = true;
                return Ok(0);
            }
            if len > CHUNK_BYTES || len > self.budget {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid session view chunk length",
                ));
            }
            self.budget -= len;
            self.chunk_remaining = len;
        }
        let len = output.len().min(self.chunk_remaining);
        let consumed = self.reader.read(&mut output[..len])?;
        if consumed == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.chunk_remaining -= consumed;
        Ok(consumed)
    }
}
