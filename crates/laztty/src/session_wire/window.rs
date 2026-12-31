use super::{PagePush, WindowPush};
#[cfg(feature = "client")]
use super::{WindowReply, WireCodec};
#[cfg(feature = "client")]
use anyhow::Result;
#[cfg(feature = "client")]
use std::io::Read;

#[cfg(test)]
mod tests;

impl WindowPush {
    pub fn is_asset(&self) -> bool {
        matches!(self.action, PagePush::Asset { .. })
    }
    /// Retained heap bytes for bounding the two queues independently of count.
    pub fn cost(&self) -> usize {
        (match &self.action {
            PagePush::Asset { bytes, mime, .. } => bytes.len() + mime.len(),
            PagePush::Closed => 0,
        }) + std::mem::size_of::<Self>()
    }
}

#[derive(Default)]
#[cfg(feature = "client")]
pub(crate) struct WindowReader(laztty_wire::WindowReader);

#[cfg(feature = "client")]
impl WindowReader {
    pub(crate) fn read_view(
        &mut self,
        reader: &mut impl Read,
        codec: WireCodec,
    ) -> Result<WindowReply> {
        self.0.read_lane(reader, codec, laztty_wire::Lane::View)
    }

    pub(crate) fn read(
        &mut self,
        reader: &mut impl Read,
        codec: WireCodec,
        push: impl FnMut(WindowPush) -> Result<()>,
    ) -> Result<WindowReply> {
        self.0.read(reader, codec, WindowPush::is_asset, push)
    }
}
