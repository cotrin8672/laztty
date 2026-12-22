use super::bounds::BoundedVec;
use anyhow::{Context, Result, ensure};
use laztty_display::{Image, ImageLayer, ImagePlacement, MAX_FRAME_IMAGE_BYTES};
use lru::LruCache;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error, Visitor},
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    num::NonZeroUsize,
    sync::Arc,
};

const MAX_PLACEMENTS: usize = 65_536;
const MAX_WIRE_IMAGE_CACHE_COUNT: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WireImageKey {
    pub id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WireImageSent {
    pub key: WireImageKey,
    pub cached: bool,
}

struct CachedEntry<V> {
    width: u32,
    height: u32,
    bytes: usize,
    value: V,
}

struct BoundedImageCache<V> {
    entries: LruCache<(u32, u64), CachedEntry<V>>,
    total_bytes: usize,
}

impl<V> Default for BoundedImageCache<V> {
    fn default() -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(MAX_WIRE_IMAGE_CACHE_COUNT).unwrap()),
            total_bytes: 0,
        }
    }
}

impl<V> BoundedImageCache<V> {
    fn get_and_touch(&mut self, id: u32, generation: u64, width: u32, height: u32) -> Option<&V> {
        let key = (id, generation);
        let entry = self.entries.peek(&key)?;
        if entry.width != width || entry.height != height {
            return None;
        }
        self.entries.get(&key).map(|entry| &entry.value)
    }

    fn insert(&mut self, key: WireImageKey, value: V) {
        if key.bytes > MAX_FRAME_IMAGE_BYTES {
            return;
        }
        let map_key = (key.id, key.generation);
        if let Some((_, old)) = self.entries.push(
            map_key,
            CachedEntry {
                width: key.width,
                height: key.height,
                bytes: key.bytes,
                value,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(key.bytes);
        while self.total_bytes > MAX_FRAME_IMAGE_BYTES {
            let Some((_, evicted)) = self.entries.pop_lru() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
    }
}

#[derive(Default)]
pub struct WireImageMetaCache {
    inner: BoundedImageCache<()>,
}

impl WireImageMetaCache {
    pub fn contains(
        &self,
        id: u32,
        generation: u64,
        width: u32,
        height: u32,
        bytes: usize,
    ) -> bool {
        self.inner
            .entries
            .peek(&(id, generation))
            .is_some_and(|e| e.width == width && e.height == height && e.bytes == bytes)
    }

    pub fn touch_or_confirm(&mut self, sent: &[WireImageSent]) {
        // Two-phase confirmation mirrors client resolution: promote cached entries first
        // so newly inserted entries in the same snapshot never evict an active asset early.
        for item in sent.iter().filter(|item| item.cached) {
            let key = item.key;
            if self
                .inner
                .get_and_touch(key.id, key.generation, key.width, key.height)
                .is_none()
                || self
                    .inner
                    .entries
                    .peek(&(key.id, key.generation))
                    .is_some_and(|e| e.bytes != key.bytes)
            {
                self.inner.insert(key, ());
            }
        }
        for item in sent.iter().filter(|item| !item.cached) {
            self.inner.insert(item.key, ());
        }
    }
}

#[derive(Default)]
pub struct WireImagePixelCache {
    inner: BoundedImageCache<Arc<[u8]>>,
}

impl WireImagePixelCache {
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner.entries.len()
    }
}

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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cached: bool,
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

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(
        size_of::<WireImage>() <= 40,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
    assert!(
        size_of::<WireImageKey>() <= 32,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
    assert!(
        size_of::<WirePlacement>() <= 52,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
    assert!(
        size_of::<WireImageSent>() <= 40,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
};

impl FrameImages {
    pub(super) fn encode(
        input: &[ImagePlacement],
        remaining_bytes: &mut usize,
        cache: Option<&WireImageMetaCache>,
        sent_assets: &mut Vec<WireImageSent>,
    ) -> Result<Self> {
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
                let is_cached = cache.is_some_and(|c| {
                    c.contains(
                        image.id,
                        image.generation,
                        image.width,
                        image.height,
                        image.rgba.len(),
                    )
                });
                let meta_key = WireImageKey {
                    id: image.id,
                    generation: image.generation,
                    width: image.width,
                    height: image.height,
                    bytes: image.rgba.len(),
                };
                sent_assets.push(WireImageSent {
                    key: meta_key,
                    cached: is_cached,
                });
                assets.push(WireImage {
                    id: image.id,
                    generation: image.generation,
                    width: image.width,
                    height: image.height,
                    rgba: if is_cached {
                        Rgba(Arc::from([]))
                    } else {
                        Rgba(image.rgba.clone())
                    },
                    cached: is_cached,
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

    pub(super) fn touch_cached(&mut self, cache: &mut WireImagePixelCache) -> Result<()> {
        for asset in &mut self.assets.0 {
            if asset.cached {
                ensure!(
                    asset.rgba.0.is_empty(),
                    "cached terminal image must omit pixel bytes"
                );
                let pixels = cache
                    .inner
                    .get_and_touch(asset.id, asset.generation, asset.width, asset.height)
                    .context("missing or mismatched cached terminal image")?
                    .clone();
                check_image(asset.width, asset.height, pixels.len())?;
                asset.rgba = Rgba(pixels);
            }
        }
        Ok(())
    }

    pub(super) fn commit_uncached(&mut self, cache: &mut WireImagePixelCache) -> Result<()> {
        for asset in &mut self.assets.0 {
            if asset.cached {
                asset.cached = false;
            } else {
                check_image(asset.width, asset.height, asset.rgba.0.len())?;
                let key = WireImageKey {
                    id: asset.id,
                    generation: asset.generation,
                    width: asset.width,
                    height: asset.height,
                    bytes: asset.rgba.0.len(),
                };
                cache.inner.insert(key, Arc::clone(&asset.rgba.0));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn resolve_cache(&mut self, cache: &mut WireImagePixelCache) -> Result<()> {
        self.touch_cached(cache)?;
        self.commit_uncached(cache)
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
                ensure!(!asset.cached, "cached terminal image was not hydrated");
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
        if serializer.is_human_readable() {
            return Err(serde::ser::Error::custom(
                "screen pixels require binary encoding",
            ));
        }
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ImageBytes;
        impl<'de> Visitor<'de> for ImageBytes {
            type Value = Rgba;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("bounded terminal image pixels")
            }

            fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                if bytes.len() > MAX_FRAME_IMAGE_BYTES {
                    return Err(E::invalid_length(bytes.len(), &self));
                }
                Ok(Rgba(Arc::from(bytes)))
            }
        }
        if deserializer.is_human_readable() {
            return Err(D::Error::custom("screen pixels require binary encoding"));
        }
        deserializer.deserialize_byte_buf(ImageBytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ciborium::Value;

    #[test]
    fn cbor_pixels_are_raw_bytes_not_strings_or_arrays() {
        let pixels = Rgba(Arc::from([0, 255, 1, 254, 2, 253, 3, 252]));
        let mut encoded = Vec::new();
        ciborium::into_writer(&pixels, &mut encoded).unwrap();
        assert_eq!(encoded, [0x48, 0, 255, 1, 254, 2, 253, 3, 252]);
        assert_eq!(
            ciborium::from_reader::<Rgba, _>(&encoded[..]).unwrap().0,
            pixels.0
        );
        assert!(serde_json::to_vec(&pixels).is_err());
        assert!(serde_json::from_str::<Rgba>(r#""AP8B/gL9A/w""#).is_err());
        for wrong in [
            Value::from("AP8B/gL9A/w"),
            Value::Array(vec![Value::from("AP8B/gL9A/w")]),
            Value::Array(vec![Value::from(42)]),
        ] {
            let mut data = Vec::new();
            ciborium::into_writer(&wrong, &mut data).unwrap();
            assert!(ciborium::from_reader::<Rgba, _>(&data[..]).is_err());
        }
    }

    #[test]
    fn image_decode_rejects_invalid_pixels_assets_and_clips() {
        let frame = crate::frame::test_frame();
        let images = || {
            let mut budget = MAX_FRAME_IMAGE_BYTES;
            FrameImages::encode(&frame.images, &mut budget, None, &mut Vec::new()).unwrap()
        };
        let mut invalid = images();
        invalid.assets.0[0].rgba = Rgba(Arc::from([1]));
        assert!(invalid.decode().is_err());
        let mut invalid = images();
        invalid.placements.0[0].asset = 1;
        assert!(invalid.decode().is_err());
        let mut invalid = images();
        invalid.placements.0[0].source = [u32::MAX, 0, 1, 2];
        assert!(invalid.decode().is_err());
    }
}
