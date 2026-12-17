//! Outgoing drag session state, MIME/file fetching over the drag route, and drop-effect mapping.
use super::{
    DragPlan,
    virtual_files::{
        MAX_VIRTUAL_BYTES, TreeCollector, VirtualFile, parse_uris, uri_name, windows_file_path,
    },
};
use crate::dnd::{DragInbox, incoming::URI_LIST, medium::format_etc, registered_format};
use laztty_terminal_api::{DndEvent, DndInput, DndKey};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use windows::Win32::System::{
    Com::{FORMATETC, TYMED_HGLOBAL, TYMED_ISTREAM},
    Ole::{
        CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    },
};

/// Waiting for client data stops after this long without progress.
const IDLE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Payload {
    Files,
    Text,
    Descriptor,
    Contents,
    Mime(u32),
}

pub(super) struct Session {
    pub(super) plan: DragPlan,
    pub(super) events: DragInbox,
    pub(super) cancelled: Cell<bool>,
    pub(super) fetching: Cell<bool>,
    pub(super) accepted: Cell<bool>,
    pub(super) effect: Cell<DROPEFFECT>,
    pub(super) performed: Cell<Option<u32>>,
    pub(super) logical: Cell<Option<u32>>,
    pub(super) cache: RefCell<HashMap<u32, Option<Vec<u8>>>>,
    pub(super) tree: RefCell<Option<Option<Rc<Vec<VirtualFile>>>>>,
    pub(super) uris: Vec<String>,
}

fn effect_operation(effect: DROPEFFECT) -> u8 {
    match effect.0 & (DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0) {
        value if value == DROPEFFECT_COPY.0 => 1,
        value if value == DROPEFFECT_MOVE.0 => 2,
        _ => 0,
    }
}

pub(super) fn confirmed_operation(
    effect: DROPEFFECT,
    performed: Option<u32>,
    logical: Option<u32>,
    allowed: u8,
) -> Option<u8> {
    [logical, performed, Some(effect.0)]
        .into_iter()
        .flatten()
        .map(|effect| effect_operation(DROPEFFECT(effect)))
        .find(|&op| op != 0 && allowed & op != 0)
}

impl Session {
    fn index_of(&self, mime: &str) -> Option<u32> {
        self.plan
            .mimes
            .iter()
            .position(|candidate| candidate == mime)
            .map(|index| index as u32)
    }

    fn text_index(&self) -> Option<u32> {
        self.plan
            .mimes
            .iter()
            .position(|mime| mime == "text/plain" || mime.starts_with("text/plain;"))
            .map(|index| index as u32)
    }

    fn uris(&self) -> Option<Vec<String>> {
        if !self.uris.is_empty() {
            return Some(self.uris.clone());
        }
        let data = self.mime_data(self.index_of(URI_LIST)?)?;
        Some(parse_uris(&data))
    }

    pub(super) fn local_paths(&self) -> Option<Vec<PathBuf>> {
        if self.plan.remote {
            return None;
        }
        let paths: Vec<_> = self
            .uris()?
            .iter()
            .filter_map(|uri| windows_file_path(uri))
            .collect();
        (!paths.is_empty()).then_some(paths)
    }

    fn remote_files(&self) -> bool {
        self.plan.remote && self.uris.iter().any(|uri| uri.starts_with("file:"))
    }

    pub(super) fn formats(&self) -> Vec<(FORMATETC, Payload)> {
        let hglobal = TYMED_HGLOBAL.0;
        let mut formats = Vec::new();
        let lazy_uri =
            !self.plan.remote && self.index_of(URI_LIST).is_some() && self.uris.is_empty();
        if lazy_uri
            || (!self.plan.remote && self.uris.iter().any(|uri| windows_file_path(uri).is_some()))
        {
            formats.push((format_etc(CF_HDROP.0, hglobal), Payload::Files));
        }
        if self.remote_files() {
            formats.push((
                format_etc(registered_format("FileGroupDescriptorW"), hglobal),
                Payload::Descriptor,
            ));
            formats.push((
                format_etc(registered_format("FileContents"), TYMED_ISTREAM.0),
                Payload::Contents,
            ));
        }
        let urls = self.uris.iter().any(|uri| !uri.starts_with("file:"));
        if self.text_index().is_some() || urls || lazy_uri {
            formats.push((format_etc(CF_UNICODETEXT.0, hglobal), Payload::Text));
        }
        for (index, mime) in self.plan.mimes.iter().enumerate() {
            if mime == URI_LIST || mime.starts_with("text/plain") {
                continue;
            }
            let name = if mime == "image/png" { "PNG" } else { mime };
            let format_id = registered_format(name);
            if format_id != 0
                && !formats
                    .iter()
                    .any(|(format, _)| format.cfFormat == format_id)
            {
                formats.push((format_etc(format_id, hglobal), Payload::Mime(index as u32)));
            }
        }
        formats
    }

    fn next_event(&self) -> Option<DndEvent> {
        self.events.next(IDLE)
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancelled.get() || self.events.cancelled()
    }

    fn fetch<T>(&self, fetch: impl FnOnce() -> Option<T>) -> Option<T> {
        // The COM wait may dispatch a reentrant call to this object.
        if self.cancelled() || self.fetching.replace(true) {
            return None;
        }
        let result = fetch();
        self.fetching.set(false);
        result
    }

    pub(super) fn send(&self, input: DndInput) -> bool {
        self.plan.link.send(input).is_ok()
    }

    pub(super) fn mime_data(&self, index: u32) -> Option<Vec<u8>> {
        if let Some(Some(data)) = self.plan.presented.get(index as usize) {
            return Some(data.clone());
        }
        if let Some(cached) = self.cache.borrow().get(&index) {
            return cached.clone();
        }
        let generation = self.plan.generation;
        let mut data = Vec::new();
        let result = self.fetch(|| {
            if !self.send(DndInput::RequestMime { generation, index }) {
                return None;
            }
            loop {
                match self.next_event()? {
                    DndEvent::DragData {
                        index: got,
                        data: chunk,
                        end,
                        ..
                    } if got == index => {
                        data.extend(chunk.0);
                        if data.len() > MAX_VIRTUAL_BYTES {
                            return None;
                        }
                        if end {
                            return Some(data);
                        }
                    }
                    _ => return None,
                }
            }
        });
        self.cache.borrow_mut().insert(index, result.clone());
        result
    }

    pub(super) fn text(&self) -> Option<String> {
        if let Some(index) = self.text_index() {
            return self
                .mime_data(index)
                .map(|data| String::from_utf8_lossy(&data).into_owned());
        }
        let urls: Vec<_> = self
            .uris()?
            .into_iter()
            .filter(|uri| !uri.starts_with("file:"))
            .collect();
        (!urls.is_empty()).then(|| urls.join("\r\n"))
    }

    pub(super) fn tree(&self) -> Option<Rc<Vec<VirtualFile>>> {
        if let Some(tree) = &*self.tree.borrow() {
            return tree.clone();
        }
        if self.fetching.get() {
            return None;
        }
        let tree = self.fetch(|| self.fetch_tree()).map(Rc::new);
        if tree.is_none() {
            self.send(DndInput::Failed {
                generation: self.plan.generation,
                error: "EIO".into(),
            });
            self.cancelled.set(true);
        }
        *self.tree.borrow_mut() = Some(tree.clone());
        tree
    }

    fn fetch_tree(&self) -> Option<Vec<VirtualFile>> {
        let generation = self.plan.generation;
        let mut collector = TreeCollector::default();
        for (index, uri) in self
            .uris
            .iter()
            .enumerate()
            .filter(|(_, uri)| uri.starts_with("file:"))
        {
            let index = u32::try_from(index + 1).ok()?;
            collector.expect(
                DndKey {
                    x: index as i32,
                    y: 0,
                    handle: 0,
                },
                uri_name(uri)?,
            )?;
            if !self.send(DndInput::RequestFile { generation, index }) {
                return None;
            }
            while !collector.done() {
                match self.next_event()? {
                    DndEvent::DragFile {
                        key,
                        kind,
                        data,
                        end,
                        ..
                    } => collector.add(key, kind, data.0, end)?,
                    _ => return None,
                }
            }
        }
        let files = collector.finish();
        (!files.is_empty()).then_some(files)
    }

    pub(super) fn feedback(&self, effect: DROPEFFECT) {
        let effect = DROPEFFECT(effect.0 & (DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0));
        if effect == self.effect.replace(effect) {
            return;
        }
        let generation = self.plan.generation;
        if effect != DROPEFFECT_NONE && !self.accepted.replace(true) {
            let mime = self.index_of(URI_LIST).unwrap_or(0);
            self.send(DndInput::Accepted { generation, mime });
        }
        self.send(DndInput::Action {
            generation,
            operation: effect_operation(effect),
        });
    }
}
