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

#[derive(Default)]
#[cfg(feature = "client")]
pub(crate) struct WindowReader(laztty_wire::WindowReader);

#[cfg(feature = "client")]
impl WindowReader {
    pub(crate) fn read(
        &mut self,
        reader: &mut impl Read,
        codec: WireCodec,
        push: impl FnMut(WindowPush) -> Result<()>,
    ) -> Result<WindowReply> {
        self.0.read(reader, codec, WindowPush::is_asset, push)
    }
}
