use super::{LIMIT, LimitedBody, Reply, read_body, read_length, write, write_body};
use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, BufReader, BufWriter, Read, Write};

const CHUNK_BYTES: usize = 64 << 10;
const VIEW_LIMIT: usize = LIMIT + (laztty_core::MAX_FRAME_IMAGE_BYTES * 4).div_ceil(3);

pub fn read_view<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T> {
    let size = read_length(reader)?;
    if size != 0 {
        return read_body(reader, size);
    }
    let chunks = ChunkReader {
        reader,
        budget: VIEW_LIMIT,
        chunk_remaining: 0,
        finished: false,
    };
    Ok(serde_json::from_reader(BufReader::with_capacity(
        CHUNK_BYTES,
        chunks,
    ))?)
}

pub fn write_view<T: Serialize>(writer: &mut impl Write, message: &T) -> Result<()> {
    let chunks = ChunkWriter {
        writer,
        budget: VIEW_LIMIT,
        started: false,
    };
    let mut body = BufWriter::with_capacity(CHUNK_BYTES, chunks);
    serde_json::to_writer(&mut body, message)?;
    if !body.get_ref().started {
        let (chunks, bytes) = body.into_parts();
        return write_body(chunks.writer, &bytes?);
    }
    let chunks = body.into_inner().map_err(|error| error.into_error())?;
    chunks.writer.write_all(&0u32.to_le_bytes())?;
    chunks.writer.flush()?;
    Ok(())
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
    started: bool,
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
        if !self.started {
            self.writer.write_all(&0u32.to_le_bytes())?;
            self.started = true;
        }
        self.writer.write_all(&(len as u32).to_le_bytes())?;
        self.writer.write_all(&bytes[..len])?;
        self.budget -= len;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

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
