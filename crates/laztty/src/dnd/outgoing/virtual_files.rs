//! URI parsing, Windows-safe file naming, remote virtual file trees, and shell descriptors.
use laztty_terminal_api::DndKey;
use std::{
    collections::{HashMap, HashSet},
    os::windows::ffi::OsStrExt,
    path::PathBuf,
};
use windows::Win32::UI::Shell::DROPFILES;

pub(super) const MAX_VIRTUAL_BYTES: usize = 1 << 30;
const MAX_VIRTUAL_ENTRIES: usize = 16384;
const FD_ATTRIBUTES: u32 = 0x4;
const FD_FILESIZE: u32 = 0x40;
const FD_PROGRESSUI: u32 = 0x4000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
pub(crate) const FILE_DESCRIPTOR_SIZE: usize = 592;

pub(crate) struct VirtualFile {
    pub path: String,
    pub directory: bool,
    pub data: Vec<u8>,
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

pub(crate) fn uri_name(uri: &str) -> Option<String> {
    let decoded = url::Url::parse(uri)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| {
            percent_encoding::percent_decode_str(url.path())
                .decode_utf8()
                .ok()
                .map(std::borrow::Cow::into_owned)
        })
        .or_else(|| {
            let path = uri.strip_prefix("file://")?;
            percent_encoding::percent_decode_str(path)
                .decode_utf8()
                .ok()
                .map(std::borrow::Cow::into_owned)
        })?;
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
    let header_bytes = size_of::<DROPFILES>() as u32;
    let mut bytes = Vec::with_capacity(header_bytes as usize);
    bytes.extend_from_slice(&header_bytes.to_le_bytes());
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
