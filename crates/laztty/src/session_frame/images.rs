use super::bounds::BoundedVec;
use anyhow::{Context, Result, ensure};
use base64::{Engine, display::Base64Display, engine::general_purpose::STANDARD_NO_PAD};
use laztty_core::{Image, ImageLayer, ImagePlacement};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error, Visitor},
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
};

const MAX_PLACEMENTS: usize = 65_536;
// Base64 expands each group of three bytes to four in the 64 MiB IPC envelope.
const MAX_RGBA_BYTES: usize = 48 << 20;
const MAX_ENCODED_BYTES: usize = 64 << 20;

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
    pub(super) fn encode(input: &[ImagePlacement]) -> Result<Self> {
        ensure!(
            input.len() <= MAX_PLACEMENTS,
            "too many terminal image placements"
        );
        let mut indices = HashMap::new();
        let mut assets = Vec::new();
        let mut placements = Vec::with_capacity(input.len());
        let mut image_bytes = 0;
        for placement in input {
            let image = &placement.image;
            let key = (image.id, image.generation);
            let asset = if let Some(&index) = indices.get(&key) {
                index
            } else {
                let index = assets.len() as u32;
                check_image(
                    image.width,
                    image.height,
                    image.rgba.len(),
                    &mut image_bytes,
                )?;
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

    pub(super) fn decode(self) -> Result<Vec<ImagePlacement>> {
        let mut image_bytes = 0;
        let mut keys = HashSet::new();
        let assets = self
            .assets
            .0
            .into_iter()
            .map(|asset| {
                check_image(
                    asset.width,
                    asset.height,
                    asset.rgba.0.len(),
                    &mut image_bytes,
                )?;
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

fn check_image(width: u32, height: u32, bytes: usize, total: &mut usize) -> Result<()> {
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4));
    ensure!(
        bytes > 0 && expected.is_some_and(|expected| expected as usize == bytes),
        "invalid terminal image dimensions"
    );
    ensure!(
        bytes <= MAX_RGBA_BYTES - *total,
        "terminal image data exceeds wire limit"
    );
    *total += bytes;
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
        serializer.collect_str(&Base64Display::new(&self.0, &STANDARD_NO_PAD))
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ImageBytes;
        impl Visitor<'_> for ImageBytes {
            type Value = Rgba;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("bounded base64 terminal image pixels")
            }

            fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
                if text.len() > MAX_ENCODED_BYTES {
                    return Err(E::invalid_length(text.len(), &self));
                }
                let bytes = STANDARD_NO_PAD.decode(text).map_err(E::custom)?;
                Ok(Rgba(Arc::from(bytes)))
            }
        }
        deserializer.deserialize_str(ImageBytes)
    }
}
