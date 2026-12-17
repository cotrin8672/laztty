//! A build digest backed by a still-open local file that cannot be written or deleted.

use super::{Scope, build};
use anyhow::{Context, Result};
use laztty_win_ipc::package::FileIdentity;
use std::{fs::File, os::windows::fs::OpenOptionsExt, path::Path};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub(crate) struct VerifiedImage {
    _held: File,
    identity: FileIdentity,
    digest: String,
}

impl VerifiedImage {
    pub(crate) fn current(scope: Scope) -> Result<Option<Self>> {
        if build::SPLIT || scope != Scope::Logon || build::cached().is_some() {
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
