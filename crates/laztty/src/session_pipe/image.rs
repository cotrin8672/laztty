//! A build digest backed by a still-open local file that cannot be written or deleted.

use super::{Scope, build};
use anyhow::{Context, Result};
use std::{
    fs::File,
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ID_INFO, FILE_SHARE_READ, FileIdInfo, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, VOLUME_NAME_GUID,
};

pub(crate) struct VerifiedImage {
    _held: File,
    identity: FileIdentity,
    digest: String,
}

impl VerifiedImage {
    pub(crate) fn current(scope: Scope) -> Result<Option<Self>> {
        if scope != Scope::Logon || build::cached().is_some() {
            return Ok(None);
        }
        let path = std::env::current_exe().context("resolve the laztty executable")?;
        // Only a packaged server has a second verification of its own file.
        if !path.with_file_name(super::generations::MANIFEST).is_file() {
            return Ok(None);
        }
        let image = Self::open(&path)?;
        if let Some(image) = &image {
            build::remember(image.digest.clone());
        }
        Ok(image)
    }

    pub(super) fn open(path: &Path) -> Result<Option<Self>> {
        // If strict sharing or local handle identities are unavailable, use
        // the original SHA checks. A path or timestamp alone is not proof.
        let Ok(file) = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
        else {
            return Ok(None);
        };
        let Some(identity) = FileIdentity::read(&file) else {
            return Ok(None);
        };
        let digest = build::sha256(&file).context("calculate the laztty build ID")?;
        Ok(Some(Self {
            _held: file,
            identity,
            digest,
        }))
    }

    pub(super) fn proves(&self, file: &File, expected: &str) -> bool {
        expected == self.digest && FileIdentity::read(file).as_ref() == Some(&self.identity)
    }
}

#[derive(PartialEq, Eq)]
struct FileIdentity {
    path: Vec<u16>,
    volume: u64,
    id: [u8; 16],
}

impl FileIdentity {
    fn read(file: &File) -> Option<Self> {
        let mut info = FILE_ID_INFO::default();
        // SAFETY: file is live and info is a writable FileIdInfo buffer of the specified size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok == 0 || info.FileId.Identifier == [0; 16] {
            return None;
        }
        Some(Self {
            path: local_path(file)?,
            volume: info.VolumeSerialNumber,
            id: info.FileId.Identifier,
        })
    }
}

fn local_path(file: &File) -> Option<Vec<u16>> {
    // A volume GUID cannot be obtained for a network share. Keep the
    // resolved stream name too: file IDs alone need not distinguish streams.
    let mut path = vec![0; 260];
    loop {
        // SAFETY: file is live and path is writable for the length we pass.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                u32::try_from(path.len()).ok()?,
                VOLUME_NAME_GUID,
            )
        } as usize;
        if len == 0 || len > 32_768 {
            return None;
        }
        if len < path.len() {
            path.truncate(len);
            return Some(path);
        }
        path.resize(len + 1, 0);
    }
}
