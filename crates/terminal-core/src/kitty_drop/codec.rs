//! OSC 72 record parsing and encoding. The payload limit applies to encoded bytes.
use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, fmt::Write as _};

pub(super) const MAX_PAYLOAD: usize = 4096;
/// Raw bytes per record: a multiple of three keeps every record independently
/// decodable, and the concatenated payloads remain one valid base64 stream.
pub(super) const RAW_PER_RECORD: usize = MAX_PAYLOAD / 4 * 3;
const MAX_FIELDS: usize = 256;

const DECODE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Metadata of one record. Integers are 32-bit signed or unsigned values.
#[derive(Clone, Debug, Default)]
pub(crate) struct Meta {
    pub kind: Option<u8>,
    pub more: bool,
    pub id: u32,
    pub op: i64,
    pub x: i64,
    pub y: i64,
    pub big_x: i64,
    pub big_y: i64,
    pub link: Option<i64>,
    pub has_x: bool,
    pub has_y: bool,
}

pub(crate) struct DropRequest {
    pub meta: Meta,
    pub payload: Vec<u8>,
}

fn integer(value: &str) -> Option<i64> {
    let value: i64 = value.parse().ok()?;
    (i64::from(i32::MIN)..=i64::from(u32::MAX))
        .contains(&value)
        .then_some(value)
}

impl DropRequest {
    pub(crate) fn parse(fields: &[u8], payload: &[u8]) -> Option<Self> {
        if fields.len() > MAX_FIELDS || payload.len() > MAX_PAYLOAD {
            return None;
        }
        let mut meta = Meta::default();
        let fields = std::str::from_utf8(fields).ok()?;
        for field in fields.split(':').filter(|field| !field.is_empty()) {
            let (key, value) = field.split_once('=')?;
            let &[key] = key.as_bytes() else {
                return None;
            };
            if !key.is_ascii_alphabetic() {
                return None;
            }
            match key {
                b't' => match value.as_bytes() {
                    [kind] if kind.is_ascii_alphabetic() => meta.kind = Some(*kind),
                    _ => return None,
                },
                b'm' => match value {
                    "0" => meta.more = false,
                    "1" => meta.more = true,
                    _ => return None,
                },
                b'i' => meta.id = value.parse().ok()?,
                b'o' => meta.op = integer(value)?,
                b'x' => {
                    meta.x = integer(value)?;
                    meta.has_x = true;
                }
                b'y' => {
                    meta.y = integer(value)?;
                    meta.has_y = true;
                }
                b'X' => meta.big_x = integer(value)?,
                b'Y' => meta.big_y = integer(value)?,
                b'T' => meta.link = Some(integer(value)?),
                // Future keys and their values are ignored.
                _ => {}
            }
        }
        Some(Self {
            meta,
            payload: payload.to_vec(),
        })
    }
}

pub(super) fn record(output: &mut String, id: u32, meta: fmt::Arguments<'_>, payload: &str) {
    write!(output, "\x1b]72;{meta}").unwrap();
    if id != 0 {
        write!(output, ":i={id}").unwrap();
    }
    write!(output, ";{payload}\x1b\\").unwrap();
}

pub(super) fn message(id: u32, meta: fmt::Arguments<'_>, payload: &str) -> Vec<u8> {
    let mut bytes = String::new();
    record(&mut bytes, id, meta, payload);
    bytes.into_bytes()
}

/// Append base64 records with `m=1`, followed by the empty `m=0` end record.
pub(super) fn data_records(output: &mut String, id: u32, header: &str, data: &[u8], end: bool) {
    for chunk in data.chunks(RAW_PER_RECORD) {
        record(
            output,
            id,
            format_args!("{header}:m=1"),
            &STANDARD.encode(chunk),
        );
    }
    if end {
        record(output, id, format_args!("{header}:m=0"), "");
    }
}

/// Base64 text that may arrive split at any record boundary.
#[derive(Default)]
pub(super) struct Base64Stream {
    pending: String,
}

impl Base64Stream {
    pub(super) fn push(&mut self, payload: &[u8], end: bool) -> Option<Vec<u8>> {
        let text = std::str::from_utf8(payload).ok()?;
        self.pending
            .extend(text.chars().filter(|c| !c.is_ascii_whitespace()));
        let complete = if end || self.pending.ends_with('=') {
            self.pending.len()
        } else {
            self.pending.len() / 4 * 4
        };
        let rest = self.pending.split_off(complete);
        let decoded = DECODE.decode(&self.pending).ok();
        self.pending = rest;
        decoded
    }
}

/// Bytes carried as raw bytes on binary codecs and base64 text on JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DndBytes(pub Vec<u8>);

const MAX_DND_WIRE_BYTES: usize = 64 << 20;

impl Serialize for DndBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&STANDARD.encode(&self.0))
        } else {
            serializer.serialize_bytes(&self.0)
        }
    }
}

impl<'de> Deserialize<'de> for DndBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DndVisitor;
        impl serde::de::Visitor<'_> for DndVisitor {
            type Value = DndBytes;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("bounded DnD payload bytes or base64 text")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
                DECODE
                    .decode(text)
                    .map(DndBytes)
                    .map_err(serde::de::Error::custom)
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                if bytes.len() > MAX_DND_WIRE_BYTES {
                    return Err(serde::de::Error::invalid_length(bytes.len(), &self));
                }
                Ok(DndBytes(bytes.to_vec()))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
                if bytes.len() > MAX_DND_WIRE_BYTES {
                    return Err(serde::de::Error::invalid_length(bytes.len(), &self));
                }
                Ok(DndBytes(bytes))
            }
        }
        if deserializer.is_human_readable() {
            deserializer.deserialize_str(DndVisitor)
        } else {
            deserializer.deserialize_byte_buf(DndVisitor)
        }
    }
}

/// An error name with an optional description of safe UTF-8.
pub(super) fn error_payload(error: &str) -> String {
    error
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}
