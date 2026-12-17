#![forbid(unsafe_code)]

use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const DECODE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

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

/// Zero-based cell and physical pixel offsets in the target pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KittyDropPosition {
    pub col: u16,
    pub row: u16,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KittyDropStatus {
    /// Use the pane's ordinary file drop behavior.
    Disabled,
    /// The pane is registered and no native drop should take place.
    Reject,
    Copy,
    Move,
}

impl KittyDropStatus {
    /// The kitty operation number: 1 for copy and 2 for move.
    pub fn operation(self) -> u8 {
        match self {
            Self::Copy => 1,
            Self::Move => 2,
            _ => 0,
        }
    }
}

/// Selects one requested item: `x` and `y` as sent by the client, and the
/// directory `handle` (`Y`) for entries of a previously listed directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DndKey {
    pub x: i32,
    pub y: i32,
    pub handle: i32,
}

/// A request from the GUI that owns the native drag for one pane.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DndInput {
    /// The native drag is over the pane. `operations` is 1 copy, 2 move, 3 both.
    Hover {
        hover: u64,
        position: KittyDropPosition,
        mimes: Vec<String>,
        operations: u8,
    },
    Leave,
    /// An actual user drop. `machine` is the GUI machine id.
    Drop {
        transfer: u64,
        position: KittyDropPosition,
        mimes: Vec<String>,
        operations: u8,
        machine: String,
    },
    /// Data for a `Read` event: `kind` is `X` (0 file, 1 symlink, handle for a
    /// directory) and `link` is `T` for a symlink.
    ReadData {
        generation: u64,
        key: DndKey,
        kind: i32,
        link: Option<u8>,
        data: DndBytes,
        end: bool,
    },
    ReadError {
        generation: u64,
        key: DndKey,
        error: String,
    },
    /// A drag gesture started in the pane.
    Gesture {
        gesture: u64,
        position: KittyDropPosition,
    },
    CancelGesture {
        gesture: u64,
    },
    /// The native drag started, or the error that prevented it.
    Started {
        generation: u64,
        error: Option<String>,
    },
    Accepted {
        generation: u64,
        mime: u32,
    },
    Action {
        generation: u64,
        operation: u8,
    },
    Dropped {
        generation: u64,
    },
    RequestMime {
        generation: u64,
        index: u32,
    },
    /// Request the one-based `text/uri-list` entry from the client.
    RequestFile {
        generation: u64,
        index: u32,
    },
    /// The OS drag finished. `operation` is only set from the target's confirmation.
    Finished {
        generation: u64,
        cancelled: bool,
        operation: Option<u8>,
    },
    /// Abort the drag and report this error to the client.
    Failed {
        generation: u64,
        error: String,
    },
}

/// Pane events for the GUI that owns the drop or drag.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DndEvent {
    /// The client changed its answer to the current hover.
    DropStatus {
        hover: u64,
        status: KittyDropStatus,
    },
    DropStarted {
        transfer: u64,
        generation: u64,
    },
    DropRejected {
        transfer: u64,
    },
    /// The client requests data of an actual drop.
    Read {
        generation: u64,
        key: DndKey,
    },
    CloseDirectory {
        generation: u64,
        handle: i32,
    },
    /// The drop ended. `operation` 0 means cancelled.
    DropFinished {
        generation: u64,
        operation: u8,
    },
    /// The client requests a drag. Pre-sent data is indexed like `mimes`.
    DragStart {
        generation: u64,
        gesture: u64,
        operations: u8,
        mimes: Vec<String>,
        presented: Vec<Option<DndBytes>>,
        machine: Option<String>,
    },
    /// One fragment of pre-sent data crossing a named session connection.
    DragPresented {
        generation: u64,
        index: u32,
        data: DndBytes,
    },
    DragData {
        generation: u64,
        index: u32,
        data: DndBytes,
        end: bool,
    },
    DragFile {
        generation: u64,
        key: DndKey,
        kind: i32,
        link: Option<u8>,
        data: DndBytes,
        end: bool,
    },
    /// `index` is the MIME index for a data error, or `None` for an aborted drag.
    DragError {
        generation: u64,
        index: Option<i32>,
        error: String,
    },
    DragCancelled {
        generation: u64,
    },
    PaneEnded,
}
