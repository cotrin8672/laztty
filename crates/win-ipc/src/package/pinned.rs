//! A manifest describes expected bytes. Keep the directory, detached signature,
//! manifest and all four verified files open through launch, not just the lease.
use super::{FileIdentity, HEXLOWER, MANIFEST, Role, SIGNATURE, VerifiedManifest};
use crate::security::{verify_private_directory, verify_private_file};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[must_use = "retain the runtime while using its paths"]
pub struct PinnedRuntime {
    manifest: VerifiedManifest,
    directory: PathBuf,
    _directory: File,
    held: Vec<(&'static str, File)>,
    /// Last verified peer image; alive only while a connection keeps it open.
    peer: Mutex<Option<(Role, Weak<File>)>>,
}

impl PinnedRuntime {
    /// Supply the executable path queried from the process handle, not argv[0].
    /// Resolve Scoop's parent junction once. Never fall back to a legacy layout.
    pub fn installed(image: &Path, role: Role, pins: &'static [[u8; 32]]) -> Result<Self> {
        check_name(image, role)?;
        let dir = image
            .parent()
            .context("no executable directory")?
            .canonicalize()?;
        let package = Self::load(dir, None, pins)?;
        package.require_local_image(image, role)?;
        Ok(package)
    }

    /// Use the generation selected by the local registry, not one from this directory.
    pub fn staged(directory: &Path, generation: &str, pins: &'static [[u8; 32]]) -> Result<Self> {
        ensure!(directory.is_absolute(), "relative runtime directory");
        Self::load(directory.to_owned(), Some(generation), pins)
    }

    fn load(dir: PathBuf, generation: Option<&str>, pins: &'static [[u8; 32]]) -> Result<Self> {
        let guard = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&dir)?;
        let metadata = guard.metadata()?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "invalid runtime directory"
        );
        let private = generation.is_some();
        if private {
            verify_private_directory(&dir)?;
        }
        let open = |name: &str| -> Result<File> {
            let file = pin_file(&dir.join(name))?;
            if private {
                verify_private_file(&file)?;
            }
            Ok(file)
        };
        let manifest = open(MANIFEST)?;
        let signature = open(SIGNATURE)?;
        let verified =
            VerifiedManifest::verify(&bounded(&manifest, 4096)?, &bounded(&signature, 64)?, pins)?;
        ensure!(
            generation.is_none_or(|expected| verified.generation() == expected),
            "runtime generation mismatch"
        );
        let mut held = Vec::with_capacity(6);
        held.extend([(MANIFEST, manifest), (SIGNATURE, signature)]);
        for (name, digest) in verified.files() {
            let file = open(name)?;
            ensure!(sha256(&file)? == digest, "runtime hash mismatch for {name}");
            held.push((name, file));
        }
        Ok(Self {
            manifest: verified,
            directory: dir,
            _directory: guard,
            held,
            peer: Mutex::default(),
        })
    }

    pub fn manifest(&self) -> &VerifiedManifest {
        &self.manifest
    }

    /// Recheck the ACLs of the same files a server already pinned at entry.
    pub fn verify_private_files(&self) -> Result<()> {
        for (_, file) in &self.held {
            verify_private_file(file)?;
        }
        Ok(())
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn path(&self, role: Role) -> PathBuf {
        self.directory.join(role.filename())
    }

    /// Also check the process token, endpoint generation and expected role at
    /// the caller. Neither a basename nor an endpoint's build string authenticates a peer.
    /// Keep the returned handle for the connection's lifetime.
    pub fn pin_peer(&self, image: &Path, role: Role) -> Result<Arc<File>> {
        check_name(image, role)?;
        let file = pin_file(image)?;
        if self.holds(&file, role) {
            return Ok(Arc::new(file));
        }
        // Hash once even when several connections arrive together.
        let mut peer = self.peer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((held_role, held)) = &*peer
            && *held_role == role
            && let Some(held) = held.upgrade()
            && same_file(&held, &file)
        {
            return Ok(held);
        }
        ensure!(
            sha256(&file)? == self.manifest.image(role),
            "unexpected peer executable"
        );
        let file = Arc::new(file);
        *peer = Some((role, Arc::downgrade(&file)));
        Ok(file)
    }

    // Shell hooks and the just-created server must use this particular local
    // file, not even the same signed bytes in another installation.
    pub fn require_local_image(&self, image: &Path, role: Role) -> Result<()> {
        check_name(image, role)?;
        ensure!(
            self.holds(&pin_file(image)?, role),
            "wrong local executable"
        );
        Ok(())
    }

    fn holds(&self, file: &File, role: Role) -> bool {
        self.held
            .iter()
            .find(|(name, _)| *name == role.filename())
            .is_some_and(|(_, held)| same_file(held, file))
    }
}

fn same_file(a: &File, b: &File) -> bool {
    FileIdentity::read(a).is_some_and(|id| FileIdentity::read(b).as_ref() == Some(&id))
}

fn check_name(image: &Path, role: Role) -> Result<()> {
    ensure!(
        image.is_absolute()
            && image
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(role.filename())),
        "wrong executable role"
    );
    Ok(())
}

/// Open only a regular file and deny replacement or writes for the handle lifetime.
/// Private staging must also verify the ACL and link count before reading.
pub fn pin_file(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "expected a regular runtime file"
    );
    Ok(file)
}

fn bounded(file: &File, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "oversized runtime metadata");
    Ok(bytes)
}

pub fn sha256(mut source: impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(HEXLOWER.encode(&hash.finalize()))
}
