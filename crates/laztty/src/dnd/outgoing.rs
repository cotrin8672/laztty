//! Drags that start in a pane. The data object serves the client's MIME data,
//! local files as CF_HDROP and files of a remote client as virtual file streams.
//! Data the OS requests during the modal drag arrives on the drag route, not
//! through the UI thread.
use super::{DndHub, DragInbox, DragRoute, PaneLink, incoming::URI_LIST, registered_format};
use laztty_core::{DndEvent, DndInput, DndKey};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    mem::ManuallyDrop,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use windows::Win32::{
    Foundation::{
        DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
        DV_E_FORMATETC, E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, S_OK,
    },
    System::{
        Com::{
            DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTREAM,
        },
        Ole::{
            CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE,
            DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl, ReleaseStgMedium,
        },
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{SHCreateMemStream, SHCreateStdEnumFmtEtc},
};
use windows_core::{BOOL, HRESULT, Ref, Result, implement};

/// Waiting for client data stops after this long without progress.
const IDLE: Duration = Duration::from_secs(30);
const MAX_VIRTUAL_BYTES: usize = 1 << 30;
const MAX_VIRTUAL_ENTRIES: usize = 16384;
const FD_ATTRIBUTES: u32 = 0x4;
const FD_FILESIZE: u32 = 0x40;
const FD_PROGRESSUI: u32 = 0x4000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
pub(crate) const FILE_DESCRIPTOR_SIZE: usize = 592;

/// A drag the pane asked to start, with everything needed outside UI state.
pub(crate) struct DragPlan {
    pub pane: u64,
    pub link: PaneLink,
    pub generation: u64,
    pub operations: u8,
    pub mimes: Vec<String>,
    pub presented: Vec<Option<Vec<u8>>>,
    /// The client runs on another machine: file URIs are not local paths.
    pub remote: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Payload {
    Files,
    Text,
    Descriptor,
    Contents,
    Mime(u32),
}

pub(crate) struct VirtualFile {
    pub path: String,
    pub directory: bool,
    pub data: Vec<u8>,
}

struct Session {
    plan: DragPlan,
    events: DragInbox,
    cancelled: Cell<bool>,
    fetching: Cell<bool>,
    accepted: Cell<bool>,
    effect: Cell<DROPEFFECT>,
    performed: Cell<Option<u32>>,
    logical: Cell<Option<u32>>,
    cache: RefCell<HashMap<u32, Option<Vec<u8>>>>,
    tree: RefCell<Option<Option<Rc<Vec<VirtualFile>>>>>,
    uris: Vec<String>,
}

fn effect_operation(effect: DROPEFFECT) -> u8 {
    match effect.0 & (DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0) {
        value if value == DROPEFFECT_COPY.0 => 1,
        value if value == DROPEFFECT_MOVE.0 => 2,
        _ => 0,
    }
}

fn confirmed_operation(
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

pub(crate) fn parse_uris(data: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(data)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// A Windows file name from the last URI segment or a directory entry.
pub(crate) fn safe_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return None;
    }
    let stem = name.split('.').next()?.trim_end().to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|number| {
            matches!(
                number,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    Some(if device {
        format!("_{name}")
    } else {
        name.to_owned()
    })
}

fn uri_name(uri: &str) -> Option<String> {
    let path = uri.strip_prefix("file://")?;
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    safe_name(
        decoded
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()?,
    )
}

pub(crate) fn windows_file_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    // Yazi emits file:// followed by its percent-encoded Windows path.
    let path = url::Url::parse(uri)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .or_else(|| {
            let path = percent_encoding::percent_decode_str(path)
                .decode_utf8()
                .ok()?;
            Some(PathBuf::from(path.as_ref()))
        })?;
    let text = path.to_str()?;
    (path.is_absolute()
        && !text.chars().any(char::is_control)
        && matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(prefix)) if matches!(
                prefix.kind(),
                std::path::Prefix::Disk(_) | std::path::Prefix::UNC(..)
                    | std::path::Prefix::VerbatimDisk(_) | std::path::Prefix::VerbatimUNC(..)
            )
        ))
    .then_some(path)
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

    fn local_paths(&self) -> Option<Vec<PathBuf>> {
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

    fn formats(&self) -> Vec<(FORMATETC, Payload)> {
        let format = |format: u16, tymed| FORMATETC {
            cfFormat: format,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: tymed as u32,
            ..Default::default()
        };
        let hglobal = TYMED_HGLOBAL.0;
        let mut formats = Vec::new();
        let lazy_uri =
            !self.plan.remote && self.index_of(URI_LIST).is_some() && self.uris.is_empty();
        if lazy_uri
            || (!self.plan.remote && self.uris.iter().any(|uri| windows_file_path(uri).is_some()))
        {
            formats.push((format(CF_HDROP.0, hglobal), Payload::Files));
        }
        if self.remote_files() {
            formats.push((
                format(registered_format("FileGroupDescriptorW"), hglobal),
                Payload::Descriptor,
            ));
            formats.push((
                format(registered_format("FileContents"), TYMED_ISTREAM.0),
                Payload::Contents,
            ));
        }
        let urls = self.uris.iter().any(|uri| !uri.starts_with("file:"));
        if self.text_index().is_some() || urls || lazy_uri {
            formats.push((format(CF_UNICODETEXT.0, hglobal), Payload::Text));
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
                formats.push((format(format_id, hglobal), Payload::Mime(index as u32)));
            }
        }
        formats
    }

    fn next_event(&self) -> Option<DndEvent> {
        self.events.next(IDLE)
    }

    fn cancelled(&self) -> bool {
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

    fn send(&self, input: DndInput) -> bool {
        self.plan.link.send(input).is_ok()
    }

    fn mime_data(&self, index: u32) -> Option<Vec<u8>> {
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

    fn text(&self) -> Option<String> {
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

    fn tree(&self) -> Option<Rc<Vec<VirtualFile>>> {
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

    fn feedback(&self, effect: DROPEFFECT) {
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

/// Collects only entries named by the URI offer and its directory listings.
#[derive(Default)]
pub(crate) struct TreeCollector {
    waiting: HashMap<DndKey, PendingEntry>,
    paths: HashSet<String>,
    handles: HashSet<i32>,
    files: Vec<VirtualFile>,
    total: usize,
}

struct PendingEntry {
    path: String,
    kind: Option<i32>,
    data: Vec<u8>,
}

impl TreeCollector {
    pub(crate) fn expect(&mut self, key: DndKey, path: String) -> Option<()> {
        if self.paths.len() >= MAX_VIRTUAL_ENTRIES || self.waiting.contains_key(&key) {
            return None;
        }
        let mut candidate = path.clone();
        let mut duplicate = 1;
        while !self.paths.insert(candidate.to_uppercase()) {
            duplicate += 1;
            candidate = format!("{path} ({duplicate})");
        }
        if candidate.encode_utf16().count() >= 260 {
            return None;
        }
        self.waiting.insert(
            key,
            PendingEntry {
                path: candidate,
                kind: None,
                data: Vec::new(),
            },
        );
        Some(())
    }

    pub(crate) fn done(&self) -> bool {
        self.waiting.is_empty()
    }

    pub(crate) fn add(&mut self, key: DndKey, kind: i32, data: Vec<u8>, end: bool) -> Option<()> {
        self.total = self.total.checked_add(data.len())?;
        let entry = self.waiting.get_mut(&key)?;
        if self.total > MAX_VIRTUAL_BYTES || entry.kind.is_some_and(|first| first != kind) {
            return None;
        }
        entry.kind = Some(kind);
        entry.data.extend(data);
        if !end {
            return Some(());
        }
        let PendingEntry { path, data, .. } = self.waiting.remove(&key)?;
        match kind {
            // FILEDESCRIPTORW has no symbolic link representation.
            1 => {}
            0 => self.files.push(VirtualFile {
                path,
                directory: false,
                data,
            }),
            handle => {
                if !self.handles.insert(handle) {
                    return None;
                }
                if !data.is_empty() {
                    let list = data.strip_suffix(&[0]).unwrap_or(&data);
                    for (index, name) in list.split(|byte| *byte == 0).enumerate() {
                        let name = safe_name(std::str::from_utf8(name).ok()?)?;
                        self.expect(
                            DndKey {
                                x: key.x,
                                y: i32::try_from(index + 1).ok()?,
                                handle,
                            },
                            format!("{path}\\{name}"),
                        )?;
                    }
                }
                self.files.push(VirtualFile {
                    path,
                    directory: true,
                    data: Vec::new(),
                });
            }
        }
        Some(())
    }

    pub(crate) fn finish(self) -> Vec<VirtualFile> {
        self.files
    }
}

/// FILEGROUPDESCRIPTORW with sizes and attributes, Unicode names below 260 units.
pub(crate) fn file_group_descriptor(files: &[VirtualFile]) -> Vec<u8> {
    let mut bytes = (files.len() as u32).to_le_bytes().to_vec();
    for file in files {
        let mut descriptor = [0u8; FILE_DESCRIPTOR_SIZE];
        let flags = FD_ATTRIBUTES | FD_FILESIZE | FD_PROGRESSUI;
        descriptor[0..4].copy_from_slice(&flags.to_le_bytes());
        let attributes = if file.directory {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        descriptor[36..40].copy_from_slice(&attributes.to_le_bytes());
        let size = file.data.len() as u64;
        descriptor[64..68].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
        descriptor[68..72].copy_from_slice(&(size as u32).to_le_bytes());
        for (index, unit) in file.path.encode_utf16().take(259).enumerate() {
            descriptor[72 + index * 2..74 + index * 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&descriptor);
    }
    bytes
}

/// DROPFILES followed by wide, double-null-terminated paths.
pub(crate) fn drop_files(paths: &[PathBuf]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(20);
    bytes.extend_from_slice(&20u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 12]);
    bytes.extend_from_slice(&1u32.to_le_bytes());
    for path in paths {
        for unit in path.as_os_str().encode_wide() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

fn hglobal(bytes: &[u8]) -> Result<HGLOBAL> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    };
    // SAFETY: Allocate, fill and unlock a movable block owned by the medium.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if handle.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        let target = GlobalLock(handle);
        if target.is_null() {
            GlobalFree(handle);
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
        GlobalUnlock(handle);
        Ok(HGLOBAL(handle))
    }
}

fn global_medium(bytes: &[u8]) -> Result<STGMEDIUM> {
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: hglobal(bytes)?,
        },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

fn read_dword(medium: &STGMEDIUM) -> Option<u32> {
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    if medium.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    // SAFETY: The caller provides a live HGLOBAL medium for the call.
    unsafe {
        let handle = medium.u.hGlobal.0;
        if handle.is_null() || GlobalSize(handle) < 4 {
            return None;
        }
        let data = GlobalLock(handle);
        if data.is_null() {
            return None;
        }
        let value = data.cast::<u32>().read_unaligned();
        GlobalUnlock(handle);
        Some(value)
    }
}

#[implement(IDataObject, Agile = false)]
struct DataObject {
    session: Rc<Session>,
    formats: Vec<(FORMATETC, Payload)>,
    performed_format: u16,
    logical_format: u16,
}

impl DataObject {
    fn find(&self, format: *const FORMATETC) -> Option<(Payload, i32)> {
        // SAFETY: OLE passes a readable FORMATETC for the call.
        let format = unsafe { format.as_ref() }?;
        self.formats.iter().find_map(|(offered, payload)| {
            (offered.cfFormat == format.cfFormat
                && offered.tymed & format.tymed != 0
                && format.dwAspect == DVASPECT_CONTENT.0)
                .then_some((*payload, format.lindex))
        })
    }
}

impl IDataObject_Impl for DataObject_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        let (payload, index) = self.find(format).ok_or(DV_E_FORMATETC)?;
        let session = &self.session;
        if session.cancelled() {
            return Err(E_FAIL.into());
        }
        match payload {
            Payload::Files => {
                global_medium(&drop_files(&session.local_paths().ok_or(DV_E_FORMATETC)?))
            }
            Payload::Text => {
                let text = session.text().ok_or(DV_E_FORMATETC)?;
                let wide: Vec<u8> = text
                    .encode_utf16()
                    .chain(Some(0))
                    .flat_map(u16::to_le_bytes)
                    .collect();
                global_medium(&wide)
            }
            Payload::Descriptor => {
                let tree = session.tree().ok_or(E_FAIL)?;
                global_medium(&file_group_descriptor(&tree))
            }
            Payload::Contents => {
                let tree = session.tree().ok_or(E_FAIL)?;
                let file = usize::try_from(index)
                    .ok()
                    .and_then(|index| tree.get(index))
                    .filter(|file| !file.directory)
                    .ok_or(DV_E_FORMATETC)?;
                // SAFETY: The stream copies the bytes.
                let stream = unsafe { SHCreateMemStream(Some(&file.data)) }.ok_or(E_OUTOFMEMORY)?;
                Ok(STGMEDIUM {
                    tymed: TYMED_ISTREAM.0 as u32,
                    u: STGMEDIUM_0 {
                        pstm: ManuallyDrop::new(Some(stream)),
                    },
                    pUnkForRelease: ManuallyDrop::new(None),
                })
            }
            Payload::Mime(index) => {
                let data = session.mime_data(index).ok_or(DV_E_FORMATETC)?;
                global_medium(&data)
            }
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        if self.find(format).is_some() {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: OLE passes a writable FORMATETC.
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        format: *const FORMATETC,
        medium: *const STGMEDIUM,
        release: BOOL,
    ) -> Result<()> {
        // SAFETY: OLE passes readable arguments for the call.
        let (Some(format), Some(medium)) = (unsafe { format.as_ref() }, unsafe { medium.as_ref() })
        else {
            return Err(E_NOTIMPL.into());
        };
        let result = if format.cfFormat == self.performed_format {
            &self.session.performed
        } else if format.cfFormat == self.logical_format {
            &self.session.logical
        } else {
            return Err(E_NOTIMPL.into());
        };
        result.set(read_dword(medium));
        if release.as_bool() {
            // SAFETY: With `release`, this object owns the medium.
            unsafe { ReleaseStgMedium(medium as *const STGMEDIUM as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let formats: Vec<FORMATETC> = self.formats.iter().map(|(format, _)| *format).collect();
        // SAFETY: The enumerator copies the formats.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource, Agile = false)]
struct DropSource {
    session: Rc<Session>,
}

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let session = &self.session;
        if escape.as_bool() || session.cancelled() {
            return DRAGDROP_S_CANCEL;
        }
        if (keys.0 & MK_LBUTTON.0) == 0 {
            if session.effect.get() == DROPEFFECT_NONE {
                return DRAGDROP_S_CANCEL;
            }
            session.send(DndInput::Dropped {
                generation: session.plan.generation,
            });
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        self.session.feedback(effect);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Run the modal OS drag. The caller must hold no UI state borrow or lock.
pub(crate) fn run(plan: DragPlan, hub: &DndHub) {
    let generation = plan.generation;
    // SAFETY: Reads the asynchronous state of the primary button.
    let held = unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
            windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.into(),
        )
    } < 0;
    if !held {
        let _ = plan.link.send(DndInput::Started {
            generation,
            error: Some("EPERM".into()),
        });
        return;
    }
    let Ok((route, events)) = DragRoute::channel(plan.pane, generation) else {
        let _ = plan.link.send(DndInput::Started {
            generation,
            error: Some("EIO".into()),
        });
        return;
    };
    if !hub.start_drag(route) {
        let _ = plan.link.send(DndInput::Started {
            generation,
            error: Some("EPERM".into()),
        });
        return;
    }
    let uris = plan
        .mimes
        .iter()
        .position(|mime| mime == URI_LIST)
        .and_then(|index| plan.presented.get(index)?.as_deref())
        .map(parse_uris)
        .unwrap_or_default();
    let mut allowed = DROPEFFECT_NONE;
    if plan.operations & 1 != 0 {
        allowed |= DROPEFFECT_COPY;
    }
    if plan.operations & 2 != 0 {
        allowed |= DROPEFFECT_MOVE;
    }
    let session = Rc::new(Session {
        plan,
        events,
        cancelled: Cell::new(false),
        fetching: Cell::new(false),
        accepted: Cell::new(false),
        effect: Cell::new(DROPEFFECT_NONE),
        performed: Cell::new(None),
        logical: Cell::new(None),
        cache: RefCell::default(),
        tree: RefCell::default(),
        uris,
    });
    let formats = session.formats();
    // Nothing the OS can carry, such as a remote URI list without file entries.
    let error = formats.is_empty().then(|| "EINVAL".to_owned());
    let refused = error.is_some();
    if !session.send(DndInput::Started { generation, error }) || refused {
        hub.finish_drag();
        return;
    }
    let data: IDataObject = DataObject {
        session: session.clone(),
        formats,
        performed_format: registered_format("Performed DropEffect"),
        logical_format: registered_format("Logical Performed DropEffect"),
    }
    .into();
    let source: IDropSource = DropSource {
        session: session.clone(),
    }
    .into();
    let mut effect = DROPEFFECT_NONE;
    // SAFETY: Both COM objects live in this STA for the whole modal loop.
    let result = unsafe { DoDragDrop(&data, &source, allowed, &mut effect) };
    let operation = (result == DRAGDROP_S_DROP && !session.cancelled())
        .then(|| {
            confirmed_operation(
                effect,
                session.performed.get(),
                session.logical.get(),
                session.plan.operations,
            )
        })
        .flatten();
    let finished = DndInput::Finished {
        generation,
        cancelled: operation.is_none(),
        operation,
    };
    hub.finish_drag();
    let _ = session.send(finished);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_completion_uses_only_a_confirmed_operation() {
        assert_eq!(confirmed_operation(DROPEFFECT_NONE, None, None, 3), None);
        assert_eq!(
            confirmed_operation(DROPEFFECT_COPY | DROPEFFECT_MOVE, None, None, 3),
            None
        );
        assert_eq!(confirmed_operation(DROPEFFECT_COPY, None, None, 3), Some(1));
        assert_eq!(
            confirmed_operation(DROPEFFECT_NONE, Some(0), Some(DROPEFFECT_MOVE.0), 3),
            Some(2)
        );
        assert_eq!(
            confirmed_operation(DROPEFFECT_NONE, Some(DROPEFFECT_MOVE.0), None, 1),
            None
        );
    }
}
