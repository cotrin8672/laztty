//! Reuse only PNGs from the immediately preceding snapshot on this window
//! connection. The reader restores them before coalescing updates for the UI.
//! Unchanged replies do not advance either side of the cache.
use super::{Reply, Surface};
use std::collections::HashMap;

// Limit duplicate compressed data per connection independently of the
// decoded frame budget. Larger documents are still sent in full.
const MAX_BYTES: usize = 16 << 20;

pub(crate) struct SurfaceCache {
    enabled: bool,
    revision: Option<u64>,
    images: HashMap<(u64, u64), String>,
}

impl SurfaceCache {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            revision: None,
            images: HashMap::new(),
        }
    }

    pub fn prepare(&mut self, reply: &mut Reply, after: Option<u64>) {
        if let Reply::Snapshot(snapshot) = reply {
            self.send(snapshot.revision, after, &mut snapshot.surfaces);
        }
    }

    fn send(&mut self, revision: u64, after: Option<u64>, surfaces: &mut [Surface]) {
        if !self.enabled {
            return;
        }
        let acknowledged = after.is_some() && self.revision == after;
        self.revision = Some(revision);
        self.advance(surfaces, |png, previous| {
            if acknowledged && previous.is_some_and(|old| old == png) {
                // The empty payload means reuse this document's PNG. All other
                // metadata (including focus and caret) still travels each time.
                *png = String::new();
            }
        });
    }

    pub fn restore(&mut self, surfaces: &mut [Surface]) {
        if self.enabled {
            self.advance(surfaces, |png, previous| {
                if png.is_empty()
                    && let Some(previous) = previous
                {
                    png.clone_from(previous);
                }
            });
        }
    }

    fn advance(
        &mut self,
        surfaces: &mut [Surface],
        mut update: impl FnMut(&mut String, Option<&String>),
    ) {
        let mut next = HashMap::new();
        let mut budget = MAX_BYTES;
        for surface in surfaces {
            let key = (surface.pane, surface.id);
            let png = &mut surface.frame.png;
            let previous = self.images.remove(&key);
            update(png, previous.as_ref());
            let len = if png.is_empty() {
                previous.as_ref().map_or(0, String::len)
            } else {
                png.len()
            };
            if len == 0 || len > budget {
                continue;
            }
            budget -= len;
            let cached = previous.filter(|old| png.is_empty() || old == png);
            next.insert(key, cached.unwrap_or_else(|| png.clone()));
        }
        self.images = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface_host::Frame;
    use laztty_surface::CellSize;

    fn page(pane: u64, png: &str) -> Surface {
        Surface {
            pane,
            id: 1,
            instance: None,
            size: CellSize { rows: 1, cols: 1 },
            frame: Frame {
                width: 1,
                height: 1,
                png: png.into(),
                caret: None,
            },
            focused: false,
            interactive: true,
        }
    }

    #[test]
    fn reuse_requires_acknowledgment_and_keeps_metadata_and_document_identity() {
        let mut writer = SurfaceCache::new(true);
        let mut reader = SurfaceCache::new(true);
        for (rev, after, omit) in [
            (1, None, false),
            (2, Some(1), true),
            (3, Some(2), true),
            (4, Some(2), false),
            (5, None, false),
        ] {
            let mut pages = [page(1, "abc"), page(2, &rev.to_string())];
            pages[0].focused = rev % 2 == 0;
            writer.send(rev, after, &mut pages);
            assert_eq!(pages[0].frame.png.is_empty(), omit);
            assert_eq!(pages[1].frame.png, rev.to_string());
            reader.restore(&mut pages);
            assert_eq!(pages[0].frame.png, "abc");
            assert_eq!(pages[0].focused, rev % 2 == 0);
        }
        writer.send(6, Some(5), &mut []);
        let mut pages = [page(1, "abc")];
        writer.send(7, Some(6), &mut pages);
        assert_eq!(pages[0].frame.png, "abc");
        SurfaceCache::new(true).send(8, Some(7), &mut pages);
        assert_eq!(pages[0].frame.png, "abc");
    }

    #[test]
    fn legacy_connections_always_send_full_frames() {
        let mut writer = SurfaceCache::new(false);
        let mut pages = [page(1, "abc")];
        writer.send(1, None, &mut pages);
        writer.send(2, Some(1), &mut pages);
        assert_eq!(pages[0].frame.png, "abc");
        assert!(writer.images.is_empty());
    }
}
