//! Offline pane WebViews transport one terminal-owned document, not an app bridge.
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlacementSize {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MountSpec {
    pub handle: String,
    pub size: PlacementSize,
    pub svg: bool,
}

impl MountSpec {
    #[cfg(any(feature = "client", test))]
    pub(crate) fn entry(&self) -> String {
        let extension = if self.svg { "svg" } else { "html" };
        format!("orzma://{}/index.{extension}", self.handle)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Surface {
    pub pane: u64,
    pub id: u64,
    pub instance: String,
    pub spec: MountSpec,
    pub interactive: bool,
}

#[derive(Serialize, Deserialize)]
pub struct PageRequest {
    pub pane: u64,
    pub id: u64,
    pub generation: u64,
    pub action: PageAction,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PageAction {
    Asset { request: u64 },
    Closed,
}

#[derive(Serialize, Deserialize)]
pub struct WindowPush {
    pub pane: u64,
    pub id: u64,
    pub generation: u64,
    pub action: PagePush,
}

#[derive(Serialize, Deserialize)]
pub enum PagePush {
    Asset {
        request: u64,
        mime: String,
        #[serde(with = "payload")]
        bytes: Vec<u8>,
        status: u16,
    },
    Closed,
}

mod payload {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.collect_str(&base64::display::Base64Display::new(bytes, &STANDARD))
        } else {
            serializer.serialize_bytes(bytes)
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        if deserializer.is_human_readable() {
            STANDARD
                .decode(String::deserialize(deserializer)?)
                .map_err(serde::de::Error::custom)
        } else {
            struct Bytes;
            impl serde::de::Visitor<'_> for Bytes {
                type Value = Vec<u8>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("asset bytes")
                }
                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                    Ok(v.to_vec())
                }
                fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                    Ok(v)
                }
            }
            deserializer.deserialize_byte_buf(Bytes)
        }
    }
}
