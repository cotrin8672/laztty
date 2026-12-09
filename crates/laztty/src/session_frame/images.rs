use super::bounds::{BoundedText, BoundedVec};
use anyhow::{Context, Result, ensure};
use base64::{Engine, display::Base64Display, engine::general_purpose::STANDARD_NO_PAD};
use laztty_core::{Image, ImageLayer, ImagePlacement, MAX_FRAME_IMAGE_BYTES};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error, SeqAccess, Visitor},
    ser::SerializeSeq,
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
};

const MAX_PLACEMENTS: usize = 65_536;
const LEGACY_RGBA_BYTES: usize = 48 << 20;
const PIXEL_CHUNK_BYTES: usize = 48 << 10;
const ENCODED_CHUNK_BYTES: usize = PIXEL_CHUNK_BYTES / 3 * 4;
const MAX_PIXEL_CHUNKS: usize = MAX_FRAME_IMAGE_BYTES.div_ceil(PIXEL_CHUNK_BYTES);

#[derive(Serialize, Deserialize)]
pub(super) struct FrameImages {
    assets: BoundedVec<WireImage, MAX_PLACEMENTS>,
    placements: BoundedVec<WirePlacement, MAX_PLACEMENTS>,
}

#[derive(Serialize, Deserialize)]
struct WireImage {
    id: u32,
    generation: u64,
    width: u32,
    height: u32,
    rgba: Rgba,
}

#[derive(Serialize, Deserialize)]
struct WirePlacement {
    asset: u32,
    layer: ImageLayer,
    z: i32,
    col: i32,
    row: i32,
    offset: [u32; 2],
    size: [u32; 2],
    source: [u32; 4],
}

impl FrameImages {
    pub(super) fn encode(input: &[ImagePlacement], remaining_bytes: &mut usize) -> Result<Self> {
        ensure!(
            input.len() <= MAX_PLACEMENTS,
            "too many terminal image placements"
        );
        let mut indices = HashMap::new();
        let mut assets = Vec::new();
        let mut placements = Vec::with_capacity(input.len());
        for placement in input {
            let image = &placement.image;
            let key = (image.id, image.generation);
            let asset = if let Some(&index) = indices.get(&key) {
                index
            } else {
                let index = assets.len() as u32;
                check_image(image.width, image.height, image.rgba.len())?;
                // The renderer has the same decoded image budget. A full
                // image cache must leave terminal text and input available.
                if image.rgba.len() > *remaining_bytes {
                    continue;
                }
                *remaining_bytes -= image.rgba.len();
                assets.push(WireImage {
                    id: image.id,
                    generation: image.generation,
                    width: image.width,
                    height: image.height,
                    rgba: Rgba(image.rgba.clone()),
                });
                indices.insert(key, index);
                index
            };
            check_source(placement.source, placement.size, image.width, image.height)?;
            placements.push(WirePlacement {
                asset,
                layer: placement.layer,
                z: placement.z,
                col: placement.col,
                row: placement.row,
                offset: placement.offset,
                size: placement.size,
                source: placement.source,
            });
        }
        Ok(Self {
            assets: BoundedVec(assets),
            placements: BoundedVec(placements),
        })
    }

    pub(super) fn byte_count(&self) -> usize {
        self.assets.0.iter().map(|asset| asset.rgba.0.len()).sum()
    }

    pub(super) fn clear(&mut self) {
        self.assets.0.clear();
        self.placements.0.clear();
    }

    pub(super) fn decode(self) -> Result<Vec<ImagePlacement>> {
        ensure!(
            self.byte_count() <= MAX_FRAME_IMAGE_BYTES,
            "terminal image data exceeds wire limit"
        );
        let mut keys = HashSet::new();
        let assets = self
            .assets
            .0
            .into_iter()
            .map(|asset| {
                check_image(asset.width, asset.height, asset.rgba.0.len())?;
                ensure!(
                    keys.insert((asset.id, asset.generation)),
                    "duplicate terminal image asset"
                );
                Ok(Image {
                    id: asset.id,
                    generation: asset.generation,
                    width: asset.width,
                    height: asset.height,
                    rgba: asset.rgba.0,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.placements
            .0
            .into_iter()
            .map(|placement| {
                let image = assets
                    .get(placement.asset as usize)
                    .context("unknown terminal image asset")?;
                check_source(placement.source, placement.size, image.width, image.height)?;
                Ok(ImagePlacement {
                    image: image.clone(),
                    layer: placement.layer,
                    z: placement.z,
                    col: placement.col,
                    row: placement.row,
                    offset: placement.offset,
                    size: placement.size,
                    source: placement.source,
                })
            })
            .collect()
    }
}

fn check_image(width: u32, height: u32, bytes: usize) -> Result<()> {
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4));
    ensure!(
        bytes > 0 && expected.is_some_and(|expected| expected as usize == bytes),
        "invalid terminal image dimensions"
    );
    Ok(())
}

fn check_source(
    [x, y, width, height]: [u32; 4],
    size: [u32; 2],
    image_w: u32,
    image_h: u32,
) -> Result<()> {
    ensure!(
        !size.contains(&0)
            && width != 0
            && height != 0
            && x.checked_add(width).is_some_and(|last| last <= image_w)
            && y.checked_add(height).is_some_and(|last| last <= image_h),
        "invalid terminal image placement"
    );
    Ok(())
}

struct Rgba(Arc<[u8]>);

impl Serialize for Rgba {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0.len() <= LEGACY_RGBA_BYTES {
            return RgbaChunk(&self.0).serialize(serializer);
        }
        let chunks = self.0.chunks(PIXEL_CHUNK_BYTES);
        let mut seq = serializer.serialize_seq(Some(chunks.len()))?;
        for bytes in chunks {
            seq.serialize_element(&RgbaChunk(bytes))?;
        }
        seq.end()
    }
}

struct RgbaChunk<'a>(&'a [u8]);

impl Serialize for RgbaChunk<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&Base64Display::new(self.0, &STANDARD_NO_PAD))
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ImageBytes;
        impl<'de> Visitor<'de> for ImageBytes {
            type Value = Rgba;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("bounded base64 terminal image pixels")
            }

            fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
                if text.len() > LEGACY_RGBA_BYTES / 3 * 4 {
                    return Err(E::invalid_length(text.len(), &self));
                }
                let bytes = STANDARD_NO_PAD.decode(text).map_err(E::custom)?;
                Ok(Rgba(Arc::from(bytes)))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bytes = Vec::new();
                let mut count = 0;
                while let Some(BoundedText(chunk)) =
                    seq.next_element::<BoundedText<ENCODED_CHUNK_BYTES>>()?
                {
                    count += 1;
                    if count > MAX_PIXEL_CHUNKS || chunk.is_empty() {
                        return Err(A::Error::custom("invalid number of terminal image chunks"));
                    }
                    let decoded = STANDARD_NO_PAD.decode(chunk).map_err(A::Error::custom)?;
                    if decoded.len() > MAX_FRAME_IMAGE_BYTES - bytes.len() {
                        return Err(A::Error::custom("terminal image data exceeds wire limit"));
                    }
                    bytes.extend(decoded);
                }
                Ok(Rgba(Arc::from(bytes)))
            }
        }
        deserializer.deserialize_any(ImageBytes)
    }
}
