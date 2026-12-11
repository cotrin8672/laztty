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
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    sync::Arc,
};

const MAX_PLACEMENTS: usize = 65_536;
const MAX_WIRE_IMAGE_CACHE_COUNT: usize = 512;
const LEGACY_RGBA_BYTES: usize = 48 << 20;
const PIXEL_CHUNK_BYTES: usize = 48 << 10;
const ENCODED_CHUNK_BYTES: usize = PIXEL_CHUNK_BYTES / 3 * 4;
const MAX_PIXEL_CHUNKS: usize = MAX_FRAME_IMAGE_BYTES.div_ceil(PIXEL_CHUNK_BYTES);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireImageKey {
    pub id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireImageSent {
    pub key: WireImageKey,
    pub cached: bool,
}

#[derive(Default)]
struct CachedEntry<V> {
    width: u32,
    height: u32,
    bytes: usize,
    seq: u64,
    value: V,
}

struct BoundedImageCache<V> {
    entries: HashMap<(u32, u64), CachedEntry<V>>,
    order: VecDeque<((u32, u64), u64)>,
    total_bytes: usize,
    next_seq: u64,
}

impl<V> Default for BoundedImageCache<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            next_seq: 0,
        }
    }
}

impl<V> BoundedImageCache<V> {
    fn touch_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }

    fn compact_if_needed(&mut self) {
        if self.order.len() > self.entries.len().saturating_mul(2).saturating_add(16) {
            let entries = &self.entries;
            self.order
                .retain(|&(key, seq)| entries.get(&key).is_some_and(|entry| entry.seq == seq));
        }
    }

    fn get_and_touch(&mut self, id: u32, generation: u64, width: u32, height: u32) -> Option<&V> {
        let key = (id, generation);
        let entry = self.entries.get(&key)?;
        if entry.width != width || entry.height != height {
            return None;
        }
        let seq = self.touch_seq();
        let entry = self.entries.get_mut(&key).unwrap();
        entry.seq = seq;
        self.order.push_back((key, seq));
        self.compact_if_needed();
        self.entries.get(&key).map(|entry| &entry.value)
    }

    fn insert(&mut self, key: WireImageKey, value: V) {
        if key.bytes > MAX_FRAME_IMAGE_BYTES {
            return;
        }
        let map_key = (key.id, key.generation);
        if let Some(old) = self.entries.remove(&map_key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.entries.len() >= MAX_WIRE_IMAGE_CACHE_COUNT
            || self.total_bytes.saturating_add(key.bytes) > MAX_FRAME_IMAGE_BYTES
        {
            let Some((evict_key, seq)) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.entries.get(&evict_key)
                && entry.seq == seq
            {
                let evicted = self.entries.remove(&evict_key).unwrap();
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
            }
        }
        let seq = self.touch_seq();
        self.total_bytes = self.total_bytes.saturating_add(key.bytes);
        self.entries.insert(
            map_key,
            CachedEntry {
                width: key.width,
                height: key.height,
                bytes: key.bytes,
                seq,
                value,
            },
        );
        self.order.push_back((map_key, seq));
        self.compact_if_needed();
    }
}

#[derive(Default)]
pub(crate) struct WireImageMetaCache {
    inner: BoundedImageCache<()>,
}

impl WireImageMetaCache {
    pub(crate) fn contains(
        &self,
        id: u32,
        generation: u64,
        width: u32,
        height: u32,
        bytes: usize,
    ) -> bool {
        self.inner
            .entries
            .get(&(id, generation))
            .is_some_and(|e| e.width == width && e.height == height && e.bytes == bytes)
    }

    pub(crate) fn touch_or_confirm(&mut self, sent: &[WireImageSent]) {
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
                    .get(&(key.id, key.generation))
                    .is_some_and(|e| e.bytes != key.bytes)
            {
                self.inner.insert(key, ());
            }
        }
        for item in sent.iter().filter(|item| !item.cached) {
            self.inner.insert(item.key, ());
        }
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        self.inner.order.len()
    }
}

#[derive(Default)]
pub(crate) struct WireImagePixelCache {
    inner: BoundedImageCache<Arc<[u8]>>,
}

impl WireImagePixelCache {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        self.inner.order.len()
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
        if !serializer.is_human_readable() {
            return serializer.serialize_bytes(&self.0);
        }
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
                formatter.write_str("bounded terminal image pixels")
            }

            fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                if bytes.len() > MAX_FRAME_IMAGE_BYTES {
                    return Err(E::invalid_length(bytes.len(), &self));
                }
                Ok(Rgba(Arc::from(bytes)))
            }

            fn visit_byte_buf<E: Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
                if bytes.len() > MAX_FRAME_IMAGE_BYTES {
                    return Err(E::invalid_length(bytes.len(), &self));
                }
                Ok(Rgba(Arc::from(bytes)))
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
        if deserializer.is_human_readable() {
            deserializer.deserialize_any(ImageBytes)
        } else {
            deserializer.deserialize_byte_buf(ImageBytes)
        }
    }
}
