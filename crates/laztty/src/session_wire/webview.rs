//! Orzma's public boundary types are opaque. Send only page metadata and
//! logical operations; asset source paths and file handles stay on the server.
use laztty_surface::{ForwardChord, MountSpec, Navigation, PageOutcome, PlacementSize};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// JavaScript may only call and emit. Host-only variants travel between
/// session peers via the separate `page_event` codec below.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind")]
pub(crate) enum NativePageEvent {
    #[serde(rename = "orzma.call")]
    Call {
        #[serde(rename = "reqId")]
        page_req: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    #[serde(rename = "orzma.emit")]
    Emit {
        event: String,
        #[serde(default)]
        payload: Value,
    },
    #[serde(skip)]
    UrlChanged(String),
    #[serde(skip)]
    Asset { request: u64, url: String },
    #[serde(skip)]
    ForwardKey {
        chord: ForwardChord,
        scan: u8,
        repeats: u16,
        text: Option<char>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Surface {
    pub pane: u64,
    pub id: u64,
    pub instance: String,
    #[serde(with = "spec")]
    pub spec: MountSpec,
    pub interactive: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub apc_offline: bool,
    pub url: Option<String>,
    #[serde(with = "chords")]
    pub keys: Vec<ForwardChord>,
}

#[derive(Serialize, Deserialize)]
pub struct PageRequest {
    pub pane: u64,
    pub id: u64,
    pub generation: u64,
    pub action: PageAction,
}

#[derive(Serialize, Deserialize)]
pub enum PageAction {
    Ready,
    Focus(bool),
    Protocol(#[serde(with = "page_event")] NativePageEvent),
    Asset { request: u64, url: String },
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
    /// Connection-wide gap after previously accepted events.
    Resync,
    Reply {
        page_req: String,
        outcome: PageOutcome,
    },
    Event {
        event: String,
        payload: Value,
    },
    Navigate(#[serde(with = "navigate")] Navigation),
    Focus(bool),
    ForwardKeys(#[serde(with = "chords")] Vec<ForwardChord>),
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

mod chords {
    use super::*;
    pub fn serialize<S: Serializer>(
        keys: &[ForwardChord],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(keys.iter().map(Chord::from))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<ForwardChord>, D::Error> {
        Ok(Vec::<Chord>::deserialize(deserializer)?
            .into_iter()
            .map(Into::into)
            .collect())
    }
}

impl From<Navigation> for Destination {
    fn from(value: Navigation) -> Self {
        match value {
            Navigation::To(url) => Self::To(url),
            Navigation::Back => Self::Back,
            Navigation::Forward => Self::Forward,
            Navigation::Reload => Self::Reload,
        }
    }
}

mod spec {
    use super::*;
    pub fn serialize<S: Serializer>(value: &MountSpec, serializer: S) -> Result<S::Ok, S::Error> {
        Mount::from(value.clone()).serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<MountSpec, D::Error> {
        Mount::deserialize(deserializer).map(Into::into)
    }
}

mod navigate {
    use super::*;
    pub fn serialize<S: Serializer>(value: &Navigation, serializer: S) -> Result<S::Ok, S::Error> {
        Destination::from(value.clone()).serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Navigation, D::Error> {
        Destination::deserialize(deserializer).map(Into::into)
    }
}

mod page_event {
    use super::*;
    pub fn serialize<S: Serializer>(
        value: &NativePageEvent,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        PageEvent::from(value.clone()).serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<NativePageEvent, D::Error> {
        PageEvent::deserialize(deserializer).map(Into::into)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) enum Destination {
    To(String),
    Back,
    Forward,
    Reload,
}

impl From<Destination> for Navigation {
    fn from(dest: Destination) -> Self {
        match dest {
            Destination::To(url) => Self::To(url),
            Destination::Back => Self::Back,
            Destination::Forward => Self::Forward,
            Destination::Reload => Self::Reload,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Chord(Vec<String>, String);
impl From<&ForwardChord> for Chord {
    fn from(value: &ForwardChord) -> Self {
        Self(value.mods().to_vec(), value.key().to_owned())
    }
}
impl From<Chord> for ForwardChord {
    fn from(Chord(mods, key): Chord) -> Self {
        Self::new(mods, key)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Mount {
    handle: String,
    url: String,
    interactive: bool,
    bridged: bool,
    preload: Vec<String>,
    forward: Vec<Chord>,
    rows: u16,
    cols: u16,
}

impl From<MountSpec> for Mount {
    fn from(spec: MountSpec) -> Self {
        Self {
            handle: spec.handle().as_str().to_owned(),
            url: spec.url().to_owned(),
            interactive: spec.interactive(),
            bridged: spec.bridged(),
            preload: spec.preload().to_vec(),
            forward: spec.forward_keys().iter().map(Chord::from).collect(),
            rows: spec.size().rows,
            cols: spec.size().cols,
        }
    }
}
impl From<Mount> for MountSpec {
    fn from(spec: Mount) -> Self {
        Self::new(
            spec.handle.as_str().into(),
            spec.url,
            PlacementSize {
                rows: spec.rows,
                cols: spec.cols,
            },
        )
        .with_interactive(spec.interactive)
        .with_bridge(spec.bridged)
        .with_preload(spec.preload)
        .with_forward_keys(spec.forward.into_iter().map(Into::into).collect())
    }
}

// NativePageEvent's public JSON decoder deliberately ignores URL and key
// notifications. Never extend the set of events a document can submit.
#[derive(Serialize, Deserialize)]
pub(super) enum PageEvent {
    Call(String, String, Value),
    Emit(String, Value),
    UrlChanged(String),
    ForwardKey(Chord, u8, u16, Option<char>),
    Asset(u64, String),
}

impl From<NativePageEvent> for PageEvent {
    fn from(event: NativePageEvent) -> Self {
        match event {
            NativePageEvent::Call {
                page_req,
                method,
                params,
            } => Self::Call(page_req, method, params),
            NativePageEvent::Emit { event, payload } => Self::Emit(event, payload),
            NativePageEvent::UrlChanged(url) => Self::UrlChanged(url),
            NativePageEvent::Asset { request, url } => Self::Asset(request, url),
            NativePageEvent::ForwardKey {
                chord,
                scan,
                repeats,
                text,
            } => Self::ForwardKey((&chord).into(), scan, repeats, text),
        }
    }
}
impl From<PageEvent> for NativePageEvent {
    fn from(event: PageEvent) -> Self {
        match event {
            PageEvent::Call(page_req, method, params) => Self::Call {
                page_req,
                method,
                params,
            },
            PageEvent::Emit(event, payload) => Self::Emit { event, payload },
            PageEvent::UrlChanged(url) => Self::UrlChanged(url),
            PageEvent::Asset(request, url) => Self::Asset { request, url },
            PageEvent::ForwardKey(chord, scan, repeats, text) => Self::ForwardKey {
                chord: chord.into(),
                scan,
                repeats,
                text,
            },
        }
    }
}
