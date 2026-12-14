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
        self.advance(surfaces, |surface, old| {
            surface.reuse_png = acknowledged && old == &surface.frame.png;
            if surface.reuse_png {
                surface.frame.png = String::new();
            }
        });
    }

    pub fn restore(&mut self, surfaces: &mut [Surface]) {
        if self.enabled {
            self.advance(surfaces, |surface, old| {
                if surface.reuse_png {
                    surface.frame.png.clone_from(old);
                }
            });
        }
    }

    fn advance(&mut self, surfaces: &mut [Surface], mut update: impl FnMut(&mut Surface, &String)) {
        let mut next = HashMap::new();
        let mut budget = MAX_BYTES;
        for surface in surfaces {
            let key = (surface.pane, surface.id);
            let previous = self.images.remove(&key);
            if let Some(old) = &previous {
                update(surface, old);
            }
            let png = &surface.frame.png;
            if surface.reuse_png {
                if let Some(old) = previous.filter(|old| old.len() <= budget) {
                    budget -= old.len();
                    next.insert(key, old);
                }
            } else if !png.is_empty() && png.len() <= budget {
                budget -= png.len();
                next.insert(key, png.clone());
            }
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
            reuse_png: false,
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
    fn empty_payload_clears_the_picture_and_never_means_reuse_on_its_own() {
        let mut writer = SurfaceCache::new(true);
        let mut reader = SurfaceCache::new(true);
        for (rev, data) in [(1, "abc"), (2, ""), (3, "abc")] {
            let mut pages = [page(1, data)];
            writer.send(rev, Some(rev - 1), &mut pages);
            assert!(!pages[0].reuse_png);
            reader.restore(&mut pages);
            assert_eq!(pages[0].frame.png, data);
            assert_eq!(writer.images, reader.images);
        }
    }

    #[test]
    fn both_ends_evict_over_budget_pages_and_retain_exact_fits() {
        let mut writer = SurfaceCache::new(true);
        let mut reader = SurfaceCache::new(true);
        let mut pages = [page(1, "a"), page(2, "b")];
        pages[0].frame.png = "a".repeat(MAX_BYTES);
        for rev in 1..=2 {
            writer.send(rev, Some(rev - 1), &mut pages);
            assert_eq!(pages[0].reuse_png, rev == 2);
            assert!(!pages[1].reuse_png);
            reader.restore(&mut pages);
            assert_eq!(writer.images, reader.images);
            assert_eq!(writer.images.len(), 1);
            assert_eq!(writer.images[&(1, 1)].len(), MAX_BYTES);
        }
        pages[0].frame.png.push('a');
        writer.send(3, Some(2), &mut pages);
        reader.restore(&mut pages);
        assert_eq!(writer.images, reader.images);
        assert_eq!(writer.images.len(), 1);
        assert_eq!(writer.images[&(2, 1)], "b");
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
