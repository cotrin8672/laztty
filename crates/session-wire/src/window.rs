//! Window traffic after StartWindow. Each direction has a single reader.
//! The server streams one ordered message per lane. A slow view or file can
//! yield at each packet boundary without disturbing the poll/ack protocol.
use super::{WireCodec, read_length};
use anyhow::{Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{self, Read, Write},
    sync::Mutex,
};

#[cfg(test)]
mod tests;

const PACKET: usize = super::codec::SUBMISSION_BYTES - 4;
const MORE: u32 = 1 << 29;
const SEQ_MASK: u32 = 0x1fff;
const MAX_PUSH: usize = 90 << 20;

#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    View = 0,
    Control = 1,
    Asset = 2,
    Image = 3,
}

impl Lane {
    fn limit(self) -> usize {
        match self {
            Self::View | Self::Image => super::LIMIT + laztty_display::MAX_FRAME_IMAGE_BYTES,
            Self::Control | Self::Asset => MAX_PUSH,
        }
    }
}

struct PacketWriter<'a, W> {
    writer: &'a Mutex<W>,
    lane: Lane,
    seq: u32,
    data: Vec<u8>,
    budget: usize,
}

impl<W: Write> PacketWriter<'_, W> {
    fn send(&mut self, more: bool) -> io::Result<()> {
        let size = self.data.len() - 4;
        if size == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let header =
            (self.lane as u32) << 30 | if more { MORE } else { 0 } | (self.seq << 16) | size as u32;
        self.data[..4].copy_from_slice(&header.to_le_bytes());
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        writer.write_all(&self.data)?;
        self.data.truncate(4);
        self.seq = (self.seq + 1) & SEQ_MASK;
        if !more {
            writer.flush()?;
        }
        Ok(())
    }
}
impl<W: Write> Write for PacketWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.data.len() == PACKET + 4 {
            self.send(true)?;
        }
        let len = buf.len().min(PACKET + 4 - self.data.len());
        self.budget = self
            .budget
            .checked_sub(len)
            .ok_or(io::ErrorKind::InvalidData)?;
        self.data.extend_from_slice(&buf[..len]);
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn write_window<W: Write, T: Serialize>(
    output: &Mutex<W>,
    codec: WireCodec,
    lane: Lane,
    value: &T,
) -> Result<()> {
    let mut writer = PacketWriter {
        writer: output,
        lane,
        seq: 0,
        data: vec![0; 4],
        budget: lane.limit(),
    };
    codec.encode(&mut writer, value)?;
    writer.send(false)?;
    Ok(())
}

#[derive(Default)]
struct Assembly {
    next: u32,
    data: Vec<u8>,
}

/// Pushes are dispatched immediately, even with no outstanding Poll. Only
/// completed view messages can release a poll or confirm image cache entries.
#[derive(Default)]
pub struct WindowReader {
    lanes: [Assembly; Lane::Image as usize + 1],
}
impl WindowReader {
    pub fn read<R: DeserializeOwned, P: DeserializeOwned>(
        &mut self,
        reader: &mut impl Read,
        codec: WireCodec,
        is_asset: fn(&P) -> bool,
        mut push: impl FnMut(P) -> Result<()>,
    ) -> Result<R> {
        loop {
            let (stream, data) = self.message(reader, None)?;
            if matches!(stream, Lane::View) {
                return codec.decode_slice(&data);
            }
            let event: P = codec.decode_slice(&data)?;
            ensure!(
                is_asset(&event) == matches!(stream, Lane::Asset),
                "unexpected window push stream"
            );
            push(event)?;
        }
    }
    pub fn read_lane<T: DeserializeOwned>(
        &mut self,
        reader: &mut impl Read,
        codec: WireCodec,
        lane: Lane,
    ) -> Result<T> {
        let (_, data) = self.message(reader, Some(lane))?;
        codec.decode_slice(&data)
    }
    fn message(
        &mut self,
        reader: &mut impl Read,
        expected: Option<Lane>,
    ) -> Result<(Lane, Vec<u8>)> {
        loop {
            let header = read_length(reader)? as u32;
            let stream = match header >> 30 {
                0 => Lane::View,
                1 => Lane::Control,
                2 => Lane::Asset,
                3 if expected == Some(Lane::Image) => Lane::Image,
                _ => anyhow::bail!("unknown window stream"),
            };
            ensure!(expected.is_none_or(|lane| lane == stream), "wrong stream");
            let seq = (header >> 16) & SEQ_MASK;
            let more = header & MORE != 0;
            let size = (header & 0xffff) as usize;
            let lane = &mut self.lanes[stream as usize];
            let limit = stream.limit();
            ensure!(
                seq == lane.next && (1..=PACKET).contains(&size) && size <= limit - lane.data.len(),
                "invalid window packet"
            );
            let start = lane.data.len();
            lane.data.resize(start + size, 0);
            reader.read_exact(&mut lane.data[start..])?;
            if more {
                lane.next = (seq + 1) & SEQ_MASK;
                continue;
            }
            let data = std::mem::take(&mut lane.data);
            lane.next = 0;
            return Ok((stream, data));
        }
    }
}
