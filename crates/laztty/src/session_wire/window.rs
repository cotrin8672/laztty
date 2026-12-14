//! Window traffic after StartWindow. Each direction has a single reader.
//! The server streams one ordered message per lane. A slow view or file can
//! yield at each packet boundary without disturbing the poll/ack protocol.
use super::{PagePush, WindowPush, WindowReply, WireCodec, codec::decode_slice, read_length};
use anyhow::{Result, ensure};
use laztty_core::lock_or_recover;
use serde::Serialize;
use std::{
    io::{self, Read, Write},
    sync::Mutex,
};

#[cfg(test)]
mod tests;

const PACKET: usize = 64 * 1024 - 4;
const MORE: u32 = 1 << 29;
const SEQ_MASK: u32 = 0x1fff;
const MAX_PUSH: usize = 90 << 20;

#[repr(u32)]
#[derive(Clone, Copy)]
pub(crate) enum Lane {
    View = 0,
    Control = 1,
    Asset = 2,
}

impl WindowPush {
    pub fn is_asset(&self) -> bool {
        matches!(self.action, PagePush::Asset { .. })
    }
    /// Retained heap bytes for bounding the two queues independently of count.
    pub fn cost(&self) -> usize {
        use serde_json::Value;
        fn value_size(v: &Value) -> usize {
            std::mem::size_of::<Value>()
                + match v {
                    Value::String(s) => s.len(),
                    Value::Array(a) => a.iter().map(value_size).sum(),
                    Value::Object(m) => m.iter().map(|(k, v)| k.len() + value_size(v)).sum(),
                    _ => 0,
                }
        }
        (match &self.action {
            PagePush::Asset { bytes, mime, .. } => bytes.len() + mime.len(),
            PagePush::Event { event, payload } => event.len() + value_size(payload),
            PagePush::Reply { page_req, outcome } => {
                page_req.len()
                    + match outcome {
                        Ok(v) => value_size(v),
                        Err(e) => e.len(),
                    }
            }
            PagePush::Navigate(laztty_surface::Navigation::To(url)) => url.len(),
            PagePush::ForwardKeys(keys) => keys
                .iter()
                .map(|k| k.key().len() + k.mods().iter().map(String::len).sum::<usize>())
                .sum(),
            _ => 0,
        }) + std::mem::size_of::<Self>()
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
        let mut writer = lock_or_recover(self.writer);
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

pub(crate) fn write_window<W: Write, T: Serialize>(
    output: &Mutex<W>,
    codec: WireCodec,
    lane: Lane,
    value: &T,
) -> Result<()> {
    let budget = if matches!(lane, Lane::View) {
        super::view::view_limit(codec)
    } else {
        MAX_PUSH
    };
    let mut writer = PacketWriter {
        writer: output,
        lane,
        seq: 0,
        data: vec![0; 4],
        budget,
    };
    match codec {
        WireCodec::Json => serde_json::to_writer(&mut writer, value)?,
        WireCodec::Binary => ciborium::into_writer(value, &mut writer)?,
    }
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
pub(crate) struct WindowReader {
    lanes: [Assembly; 3],
}
impl WindowReader {
    pub(crate) fn read(
        &mut self,
        reader: &mut impl Read,
        codec: WireCodec,
        mut push: impl FnMut(WindowPush) -> Result<()>,
    ) -> Result<WindowReply> {
        loop {
            let header = read_length(reader)? as u32;
            let index = (header >> 30) as usize;
            ensure!(index < 3, "unknown window stream");
            let seq = (header >> 16) & SEQ_MASK;
            let more = header & MORE != 0;
            let size = (header & 0xffff) as usize;
            let lane = &mut self.lanes[index];
            let limit = if index == 0 {
                super::view::view_limit(codec)
            } else {
                MAX_PUSH
            };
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
            if index == 0 {
                return decode_slice(&data, codec);
            }
            let event: WindowPush = decode_slice(&data, codec)?;
            ensure!(
                event.is_asset() == (index == 2),
                "unexpected window push stream"
            );
            push(event)?;
        }
    }
}
