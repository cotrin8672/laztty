//! Terminal-owned state; no legacy registrations or PTY event uplink.
#[cfg(feature = "apc-fuzzing")]
#[path = "test_support/fuzz.rs"]
pub(crate) mod fuzz_support;
pub(crate) mod placeholder;
#[cfg(test)]
mod tests;
mod transfer;
pub(crate) mod wire;

use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
use transfer::{Complete, MAX_DOCUMENT, Upload};
use wire::{Code, Delete, Format, Operation, Placement, Quiet, Ref};

const MAX_CONTENT: usize = 64 * 1024 * 1024;
const GLOBAL_CONTENT_LIMIT: usize = 256 * 1024 * 1024;
static LIVE_CONTENT_BYTES: AtomicUsize = AtomicUsize::new(0);
const MAX_CONTENT_COUNT: usize = 256;
const MAX_PLACEMENTS: usize = 64;

type Id = NonZeroU32;
type Serial = u64;

#[derive(Debug)]
pub struct Document {
    text: String,
    svg: bool,
    _budget: ContentBudget,
}

impl Document {
    /// Build a bounded in-memory document without registering it in a pane.
    pub fn new(text: String, svg: bool) -> Option<Self> {
        if text.len() > MAX_DOCUMENT {
            return None;
        }
        let budget = ContentBudget::reserve(text.len()).ok()?;
        Some(Self {
            text,
            svg,
            _budget: budget,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn svg(&self) -> bool {
        self.svg
    }
}

#[derive(Debug)]
struct ContentBudget(usize);

impl ContentBudget {
    fn reserve(bytes: usize) -> Result<Self, Code> {
        LIVE_CONTENT_BYTES
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes)
                    .filter(|total| *total <= GLOBAL_CONTENT_LIMIT)
            })
            .map(|_| Self(bytes))
            .map_err(|_| Code::Full)
    }
}

impl Drop for ContentBudget {
    fn drop(&mut self) {
        LIVE_CONTENT_BYTES.fetch_sub(self.0, Ordering::Relaxed);
    }
}

struct Resource {
    document: Arc<Document>,
    number: Option<Id>,
    used: Serial,
    created: Serial,
}

#[derive(Clone, Copy)]
struct Draw {
    content: Id,
    placement: Placement,
}

/// Grid projection is not a source of document authority. Implementations
/// commit a placement wholly or leave the old grid unchanged on error.
pub(crate) trait Grid {
    fn place(
        &mut self,
        key: Serial,
        placement: Placement,
        parent: Option<Serial>,
    ) -> Result<(), Code>;
    fn visible(&self, key: Serial) -> bool;
    fn remove(&mut self, key: Serial);
}

/// Constructed only in a terminal with offline APC enabled by its host.
#[derive(Default)]
pub(crate) struct State {
    upload: Upload,
    content: BTreeMap<Id, Resource>,
    draws: BTreeMap<Serial, Draw>,
    next_id: u32,
    revision: Serial,
    bytes: usize,
}

impl State {
    pub(crate) fn dispatch(
        &mut self,
        grid: &mut impl Grid,
        payload: &[u8],
        now: Instant,
    ) -> Option<Vec<u8>> {
        self.upload.expire(now);
        let frame = match wire::parse(payload) {
            Ok(frame) => frame,
            Err(error) => {
                if payload.starts_with(b"Om=") {
                    self.upload.abort();
                }
                return reply(error.reference, None, error.quiet, Err(error.code));
            }
        };
        let quiet = frame.quiet.unwrap_or(Quiet::None);
        match frame.operation {
            Operation::Query(query, data) => query_reply(query, data),
            Operation::Transfer(request, more, bytes) => {
                let result = self.upload.start(request, quiet, more, bytes, now);
                self.finish(grid, result)
            }
            Operation::Continue(more, bytes) => {
                let result = self.upload.next(frame.quiet, more, bytes, now);
                self.finish(grid, result)
            }
            Operation::Place(reference, placement) => {
                let result = self
                    .resolve(reference)
                    .and_then(|id| self.place(grid, id, placement, false).map(|_| id));
                let result = result.map(|id| (id, None));
                reply(Some(reference), placement.id, quiet, result)
            }
            Operation::Delete(delete) => {
                self.upload.abort();
                let result = self.delete(grid, delete).map(|id| (id, None));
                reply(delete.target, delete.placement, quiet, result)
            }
        }
    }

    pub(crate) fn virtual_targets(
        &self,
        content: Id,
        name: Option<Id>,
    ) -> impl Iterator<Item = (Serial, Placement)> + '_ {
        self.draws.iter().filter_map(move |(&serial, draw)| {
            (draw.content == content
                && matches!(draw.placement.anchor, wire::Anchor::Virtual)
                && name.is_none_or(|requested| draw.placement.id == Some(requested)))
            .then_some((serial, draw.placement))
        })
    }

    pub(crate) fn document(&self, key: u64) -> Option<Arc<Document>> {
        let draw = self.draws.get(&key)?;
        Some(self.content.get(&draw.content)?.document.clone())
    }

    /// Grid-owned lifetime (anchor removal or screen exit) does not release
    /// data with other placements, but frees the placement slot immediately.
    pub(crate) fn forget_placement(&mut self, key: u64) {
        self.draws.remove(&key);
    }

    pub(crate) fn transfer_deadline(&self) -> Option<Instant> {
        self.upload.deadline()
    }

    pub(crate) fn expire_transfer(&mut self, now: Instant) {
        self.upload.expire(now);
    }

    pub(crate) fn cancel_transfer(&mut self) {
        self.upload.abort();
    }

    fn finish(
        &mut self,
        grid: &mut impl Grid,
        result: Result<Option<Complete>, transfer::Failure>,
    ) -> Option<Vec<u8>> {
        match result {
            Ok(Some(doc)) => {
                let reference = doc.request.reference;
                let placement = doc.request.placement.and_then(|place| place.id);
                let quiet = doc.quiet;
                let result = self.install(grid, doc);
                reply(Some(reference), placement, quiet, result)
            }
            Err(error) => reply(
                error.request.map(|request| request.reference),
                None,
                error.quiet,
                Err(error.code),
            ),
            Ok(None) => None,
        }
    }

    fn install(&mut self, grid: &mut impl Grid, doc: Complete) -> Result<(Id, Option<Id>), Code> {
        let (id, number) = match doc.request.reference {
            Ref::Id(id) => (id, None),
            Ref::Number(number) => (self.allocate()?, Some(number)),
        };
        let size = doc.text.len();
        let retire = self.evictions(id, size)?;
        let document =
            Document::new(doc.text, doc.request.format == Format::Svg).ok_or(Code::Full)?;
        let used = self.tick()?;
        // Provision the new placement before changing content or deleting old
        // placements. A failed grid operation leaves the old document intact.
        let next = doc
            .request
            .placement
            .map(|placement| self.place(grid, id, placement, true))
            .transpose()?;
        self.remove_draws(grid, |key, draw| draw.content == id && Some(key) != next);
        for old in retire {
            self.remove_content(old);
        }
        self.remove_content(id);
        self.content.insert(
            id,
            Resource {
                document: Arc::new(document),
                number,
                used,
                created: used,
            },
        );
        self.bytes += size;
        Ok((id, number))
    }

    fn place(
        &mut self,
        grid: &mut impl Grid,
        id: Id,
        placement: Placement,
        replace_document: bool,
    ) -> Result<Serial, Code> {
        let previous = placement.id.and_then(|p| self.named_placement(id, p));
        if self.draws.len() >= MAX_PLACEMENTS && previous.is_none() {
            return Err(Code::Full);
        }
        let parent = match placement.anchor {
            wire::Anchor::Relative {
                id: owner,
                placement: parent,
                ..
            } => {
                let key = self.named_placement(owner, parent).ok_or(Code::NotFound)?;
                if previous == Some(key)
                    || (replace_document && owner == id)
                    || matches!(
                        self.draws[&key].placement.anchor,
                        wire::Anchor::Relative { .. }
                    )
                {
                    return Err(Code::Invalid);
                }
                Some(key)
            }
            _ => None,
        };
        let used = self.tick()?;
        // Moving a named placement keeps its identity and relative children.
        // A new document instead gets a fresh identity; install retires the
        // old placement family only after the new one succeeds.
        let key = if replace_document {
            used
        } else {
            previous.unwrap_or(used)
        };
        grid.place(key, placement, parent)?;
        self.draws.insert(
            key,
            Draw {
                content: id,
                placement,
            },
        );
        if let Some(doc) = self.content.get_mut(&id) {
            doc.used = used;
        }
        Ok(key)
    }

    fn named_placement(&self, id: Id, placement: Id) -> Option<u64> {
        self.draws.iter().find_map(|(&key, draw)| {
            (draw.content == id && draw.placement.id == Some(placement)).then_some(key)
        })
    }

    fn delete(&mut self, grid: &mut impl Grid, delete: Delete) -> Result<Id, Code> {
        let target = delete
            .target
            .map(|target| self.resolve(target))
            .transpose()?;
        let keys: Vec<_> = self
            .draws
            .iter()
            .filter_map(|(&key, draw)| {
                let affected = if let Some(id) = target {
                    draw.content == id
                        && delete
                            .placement
                            .is_none_or(|p| draw.placement.id == Some(p))
                } else {
                    !matches!(draw.placement.anchor, wire::Anchor::Virtual) && grid.visible(key)
                };
                affected.then_some((key, draw.content))
            })
            .collect();
        if delete.placement.is_some() && keys.is_empty() {
            return Err(Code::NotFound);
        }
        for (key, _) in &keys {
            self.remove_draws(grid, |candidate, _| candidate == *key);
        }
        if delete.release {
            for id in keys.into_iter().map(|(_, id)| id).chain(target) {
                if !self.referenced(id) {
                    self.remove_content(id);
                }
            }
        }
        // Delete-all has no wire identity and never sends a response.
        Ok(target.unwrap_or(Id::MIN))
    }

    fn remove_draws(
        &mut self,
        grid: &mut impl Grid,
        mut matches: impl FnMut(Serial, Draw) -> bool,
    ) {
        let mut remove: Vec<_> = self
            .draws
            .iter()
            .filter_map(|(&key, &draw)| matches(key, draw).then_some((key, draw)))
            .collect();
        let parents = remove.clone();
        for (_, parent) in parents {
            let Some(placement) = parent.placement.id else {
                continue;
            };
            remove.extend(self.draws.iter().filter_map(|(&key, &draw)| {
                matches!(draw.placement.anchor,
                    wire::Anchor::Relative { id, placement: p, .. } if id == parent.content && p == placement)
                    .then_some((key, draw))
            }));
        }
        for (key, _) in remove {
            if self.draws.remove(&key).is_some() {
                grid.remove(key);
            }
        }
    }

    fn referenced(&self, id: Id) -> bool {
        self.draws.values().any(|draw| draw.content == id)
    }

    fn evictions(&self, replacing: Id, size: usize) -> Result<Vec<Id>, Code> {
        if size > MAX_DOCUMENT {
            return Err(Code::Full);
        }
        let old = self.content.get(&replacing);
        let mut bytes = self.bytes - old.map_or(0, |old| old.document.text.len()) + size;
        let mut count = self.content.len() + usize::from(old.is_none());
        let mut lru: Vec<_> = self
            .content
            .iter()
            .filter(|(id, _)| **id != replacing && !self.referenced(**id))
            .collect();
        lru.sort_unstable_by_key(|(_, entry)| entry.used);
        let mut retire = Vec::new();
        for (id, entry) in lru {
            if bytes <= MAX_CONTENT && count <= MAX_CONTENT_COUNT {
                break;
            }
            bytes -= entry.document.text.len();
            count -= 1;
            retire.push(*id);
        }
        (bytes <= MAX_CONTENT && count <= MAX_CONTENT_COUNT)
            .then_some(retire)
            .ok_or(Code::Full)
    }

    fn remove_content(&mut self, id: Id) {
        if let Some(entry) = self.content.remove(&id) {
            self.bytes -= entry.document.text.len();
        }
    }

    fn resolve(&self, reference: Ref) -> Result<Id, Code> {
        match reference {
            Ref::Id(id) => self.content.contains_key(&id).then_some(id),
            Ref::Number(number) => self
                .content
                .iter()
                .filter(|(_, resource)| resource.number == Some(number))
                .max_by_key(|(_, resource)| resource.created)
                .map(|(&id, _)| id),
        }
        .ok_or(Code::NotFound)
    }

    fn allocate(&mut self) -> Result<Id, Code> {
        loop {
            self.next_id = self.next_id.checked_add(1).ok_or(Code::Full)?;
            let id = Id::new(self.next_id).ok_or(Code::Full)?;
            if !self.content.contains_key(&id) {
                return Ok(id);
            }
        }
    }

    fn tick(&mut self) -> Result<u64, Code> {
        self.revision = self.revision.checked_add(1).ok_or(Code::Full)?;
        Ok(self.revision)
    }
}

fn query_reply(query: wire::Query, data: &[u8]) -> Option<Vec<u8>> {
    let id = query.id;
    let reference = Some(Ref::Id(id));
    let Some(action) = query.action else {
        let result = decode_probe(data)
            .ok_or(Code::Invalid)
            .and_then(|bytes| transfer::document(wire::Format::Html, query.compressed, bytes))
            .map(|_| (id, None));
        return reply(reference, None, Quiet::None, result);
    };
    let mut fields = format!("i={id}");
    if matches!(action, b't' | b'T' | b'p' | b'd') {
        fields.push_str(&format!(",e={}", char::from(action)));
        if query.virtual_placement && matches!(action, b'T' | b'p') {
            fields.push_str(",U=1");
        }
        if query.stationary && matches!(action, b'T' | b'p') {
            fields.push_str(",C=1");
        }
        if query.compressed && matches!(action, b't' | b'T') {
            fields.push_str(",o=z");
        }
    }
    Some(format!("\x1b_O{fields};OK\x1b\\").into_bytes())
}

fn decode_probe(data: &[u8]) -> Option<Vec<u8>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.decode(data).ok()
}

fn reply(
    reference: Option<Ref>,
    placement: Option<Id>,
    quiet: Quiet,
    result: Result<(Id, Option<Id>), Code>,
) -> Option<Vec<u8>> {
    let reference = reference?;
    if !quiet.allows(result.is_ok()) {
        return None;
    }
    let (mut fields, status) = match result {
        Ok((id, Some(number))) => (format!("i={id},I={number}"), "OK"),
        Ok((id, None)) => (format!("i={id}"), "OK"),
        Err(code) => (
            match reference {
                Ref::Id(id) => format!("i={id}"),
                Ref::Number(number) => format!("I={number}"),
            },
            code.ascii(),
        ),
    };
    if let Some(p) = placement {
        fields.push_str(&format!(",p={p}"));
    }
    Some(format!("\x1b_O{fields};{status}\x1b\\").into_bytes())
}
