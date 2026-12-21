//! Data of a native drop, read only after the user released it and only for
//! the dropped paths and the directories listed beneath them.
use super::{DndHub, PaneLink};
use laztty_terminal_api::{DndBytes, DndEvent, DndInput, DndKey};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub(crate) const URI_LIST: &str = "text/uri-list";
pub(crate) const TEXT: &str = "text/plain";
pub(crate) const PNG: &str = "image/png";
/// Bytes per reply; a multiple of 3 keeps each record independently decodable.
const CHUNK: usize = 3072 * 32;
const MAX_HANDLES: usize = 128;
const MAX_DIRECTORY_BYTES: usize = 4 << 20;
const MAX_TRANSFER: u64 = 4 << 30;
// The encoded URI list stays within the receive cap used by Yazi.
const MAX_URI_BYTES: usize = 1024 * 1024 / 4 * 3;

/// Formats present in the dragged data object.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct DropOffer {
    pub files: bool,
    pub text: bool,
    pub url: bool,
    pub png: bool,
}

impl DropOffer {
    #[cfg(test)]
    pub(crate) const FILES: Self = Self {
        files: true,
        text: false,
        url: false,
        png: false,
    };

    pub(crate) fn mimes(self) -> Vec<String> {
        let mut mimes = Vec::new();
        if self.files || self.url {
            mimes.push(URI_LIST.to_owned());
        }
        if self.text {
            mimes.push(TEXT.to_owned());
        }
        if self.png {
            mimes.push(PNG.to_owned());
        }
        mimes
    }
}

/// Copy, move or both, as allowed by the drag source.
pub(crate) fn operations(copy: bool, move_allowed: bool) -> u8 {
    u8::from(copy) | (u8::from(move_allowed) << 1)
}

/// What the drop released: copied when the drop happened, never file contents.
#[derive(Default)]
pub(crate) struct DropData {
    pub paths: Vec<PathBuf>,
    pub text: Option<String>,
    pub url: Option<String>,
    pub png: Option<Vec<u8>>,
}

impl DropData {
    pub(crate) fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.text.is_none() && self.url.is_none() && self.png.is_none()
    }
}

pub(crate) fn uri_list(paths: &[PathBuf], url: Option<&str>) -> Option<String> {
    let mut uris = String::new();
    for path in paths {
        let url = url::Url::from_file_path(path).ok()?;
        if uris.len() + url.as_str().len() + 2 > MAX_URI_BYTES {
            return None;
        }
        uris.push_str(url.as_str());
        uris.push_str("\r\n");
    }
    if let Some(url) = url {
        if uris.len() + url.len() + 2 > MAX_URI_BYTES {
            return None;
        }
        uris.push_str(url);
        uris.push_str("\r\n");
    }
    (!uris.is_empty()).then_some(uris)
}

/// Serve the pane's data requests for its next drop on a background thread.
pub(crate) fn serve(
    hub: &DndHub,
    pane: u64,
    transfer: u64,
    link: PaneLink,
    mimes: Vec<String>,
    data: DropData,
    same_window: bool,
) {
    let (jobs, receive) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    hub.start_reader(pane, transfer, jobs, alive.clone());
    let mut server = Server {
        link,
        alive,
        uri_list: None,
        mimes,
        data,
        same_window,
        handles: HashMap::new(),
        next_handle: 2,
        sent: 0,
    };
    let spawned = thread::Builder::new()
        .name("laztty drop data".into())
        .spawn(move || {
            for job in receive {
                if !server.alive.load(Ordering::Acquire) {
                    break;
                }
                server.handle(job);
            }
        });
    if let Err(error) = spawned {
        hub.stop_reader(pane, transfer);
        tracing::warn!("start drop transfer: {error}");
    }
}

struct Server {
    link: PaneLink,
    alive: Arc<AtomicBool>,
    mimes: Vec<String>,
    uri_list: Option<String>,
    data: DropData,
    same_window: bool,
    handles: HashMap<i32, Directory>,
    next_handle: i32,
    sent: u64,
}

struct Directory {
    // Keep the exact directory from being renamed/replaced between requests.
    _handle: File,
    path: PathBuf,
    entries: Vec<String>,
}

fn errno(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EPERM",
        _ => "EIO",
    }
}

impl Server {
    fn handle(&mut self, job: DndEvent) {
        match job {
            DndEvent::Read { generation, key } => {
                if let Err(error) = self.read(generation, key) {
                    let _ = self.link.send_data(DndInput::ReadError {
                        generation,
                        key,
                        error: error.into(),
                    });
                }
            }
            DndEvent::CloseDirectory { generation, handle }
                if self.handles.remove(&handle).is_none() =>
            {
                let key = DndKey { x: 0, y: 0, handle };
                let _ = self.link.send_data(DndInput::ReadError {
                    generation,
                    key,
                    error: "EINVAL".into(),
                });
            }
            _ => {}
        }
    }

    fn reply(
        &self,
        generation: u64,
        key: DndKey,
        kind: i32,
        link: Option<u8>,
        data: Vec<u8>,
        end: bool,
    ) -> Result<(), &'static str> {
        self.link
            .send_data(DndInput::ReadData {
                generation,
                key,
                kind,
                link,
                data: DndBytes(data),
                end,
            })
            .map_err(|_| "EIO")
    }

    fn read(&mut self, generation: u64, key: DndKey) -> Result<(), &'static str> {
        if key.handle == 0 && key.y == 0 {
            let mime = usize::try_from(i64::from(key.x) - 1)
                .ok()
                .and_then(|index| self.mimes.get(index))
                .ok_or("ENOENT")?;
            let data = match mime.as_str() {
                URI_LIST => {
                    if self.uri_list.is_none() {
                        self.uri_list = uri_list(&self.data.paths, self.data.url.as_deref());
                    }
                    self.uri_list.as_ref().ok_or("EIO")?.as_bytes().to_vec()
                }
                TEXT => self.data.text.as_ref().ok_or("EIO")?.as_bytes().to_vec(),
                PNG => self.data.png.as_ref().ok_or("EIO")?.clone(),
                _ => return Err("ENOENT"),
            };
            return self.reply_bytes(generation, key, 0, data);
        }
        // Defense in depth against a pane reading files it dragged itself.
        if self.same_window {
            return Err("EPERM");
        }
        let path = if key.handle == 0 {
            let index = usize::try_from(i64::from(key.y) - 1).map_err(|_| "ENOENT")?;
            match self.data.paths.get(index) {
                Some(path) => path.clone(),
                None if index == self.data.paths.len() && self.data.url.is_some() => {
                    return Err("EUNKNOWN");
                }
                None => return Err("ENOENT"),
            }
        } else {
            let directory = self.handles.get(&key.handle).ok_or("EINVAL")?;
            let index = usize::try_from(i64::from(key.x) - 1).map_err(|_| "ENOENT")?;
            directory
                .path
                .join(directory.entries.get(index).ok_or("ENOENT")?)
        };
        self.entry(generation, key, &path)
    }

    fn entry(&mut self, generation: u64, key: DndKey, path: &Path) -> Result<(), &'static str> {
        // Do not follow a final symlink or other reparse point. Keep the
        // opened entry pinned against replacement until its data is copied.
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|error| errno(&error))?;
        let metadata = file.metadata().map_err(|error| errno(&error))?;
        let kind = metadata.file_type();
        if kind.is_symlink() {
            let target = fs::read_link(path).map_err(|error| errno(&error))?;
            let link = if kind.is_symlink_dir() {
                Some(2)
            } else if kind.is_symlink_file() {
                Some(1)
            } else {
                None
            };
            let target = target.to_string_lossy().replace('\\', "/");
            return self.reply(generation, key, 1, link, target.into_bytes(), true);
        }
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("EINVAL");
        }
        if kind.is_dir() {
            if self.handles.len() >= MAX_HANDLES {
                return Err("ENOMEM");
            }
            let mut entries = Vec::new();
            let mut bytes = 0;
            for entry in fs::read_dir(path).map_err(|error| errno(&error))? {
                let entry = entry.map_err(|error| errno(&error))?;
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
                    continue;
                }
                if let Ok(name) = entry.file_name().into_string() {
                    bytes += name.len() + 1;
                    if bytes > MAX_DIRECTORY_BYTES {
                        return Err("ENOMEM");
                    }
                    entries.push(name);
                }
            }
            let handle = self.next_handle;
            self.next_handle = self.next_handle.checked_add(1).ok_or("ENOMEM")?;
            let listing = entries.join("\0").into_bytes();
            self.handles.insert(
                handle,
                Directory {
                    _handle: file,
                    path: path.to_owned(),
                    entries,
                },
            );
            return self.reply_bytes(generation, key, handle, listing);
        }
        if !kind.is_file() {
            return Err("EINVAL");
        }
        let mut buffer = vec![0; CHUNK];
        loop {
            let mut filled = 0;
            while filled < CHUNK {
                match file.read(&mut buffer[filled..]) {
                    Ok(0) => break,
                    Ok(read) => filled += read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(errno(&error)),
                }
            }
            self.sent += filled as u64;
            if self.sent > MAX_TRANSFER {
                return Err("EFBIG");
            }
            if !self.alive.load(Ordering::Acquire) {
                return Ok(());
            }
            let end = filled < CHUNK;
            self.reply(generation, key, 0, None, buffer[..filled].to_vec(), end)?;
            if end {
                return Ok(());
            }
        }
    }

    fn reply_bytes(
        &self,
        generation: u64,
        key: DndKey,
        kind: i32,
        data: Vec<u8>,
    ) -> Result<(), &'static str> {
        for chunk in data.chunks(CHUNK) {
            if !self.alive.load(Ordering::Acquire) {
                return Ok(());
            }
            self.reply(generation, key, kind, None, chunk.to_vec(), false)?;
        }
        self.reply(generation, key, kind, None, Vec::new(), true)
    }
}
