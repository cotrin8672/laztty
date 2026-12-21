use crate::{
    persistence::{CwdSource, ExitState, OwnerKind, Relationship, Resume},
    session_wire::{ProgramArgument, ProgramRule},
};
use std::{
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileIdInfo, GetBinaryTypeW, GetDriveTypeW, GetFileInformationByHandleEx,
};

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) struct Lookup {
    pub record: Arc<Resume>,
    pub path: Option<String>,
    pub saved: PathBuf,
    pub default: PathBuf,
}

#[derive(Clone)]
pub(super) struct Resolved {
    pub image: Option<PathBuf>,
    pub cwd: PathBuf,
    pub reason: Option<String>,
    files: Option<Arc<(Identity, Identity)>>,
}

struct Identity {
    // Keep both generations open while comparing file IDs after a prompt.
    _handle: File,
    volume: u64,
    id: [u8; 16],
    version: Option<(u64, u64)>,
}

enum OpenFor {
    Prompt,
    Launch,
    Directory,
}

impl Identity {
    fn read(path: &Path, purpose: OpenFor) -> Option<Self> {
        let directory = matches!(purpose, OpenFor::Directory);
        let file = OpenOptions::new()
            .read(true)
            .share_mode(match purpose {
                // Allow updaters to rename the original while the user decides.
                OpenFor::Prompt => FILE_SHARE_READ | FILE_SHARE_DELETE,
                OpenFor::Launch => FILE_SHARE_READ,
                OpenFor::Directory => FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            })
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if metadata.is_dir() != directory {
            return None;
        }
        let mut info = FILE_ID_INFO::default();
        // SAFETY: file stays open and info has the exact FileIdInfo output layout.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        };
        (ok != 0).then(|| Self {
            _handle: file,
            volume: info.VolumeSerialNumber,
            id: info.FileId.Identifier,
            version: (!directory).then(|| (metadata.last_write_time(), metadata.file_size())),
        })
    }
}

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        (self.volume, self.id, self.version) == (other.volume, other.id, other.version)
    }
}

fn disk(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    if !path.is_absolute() {
        return false;
    }
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a nul-terminated drive root. Accept only local
    // removable, fixed, CD-ROM and RAM drives, never a mapped network drive.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

fn canonical(path: &Path) -> Option<PathBuf> {
    if !disk(path) {
        return None;
    }
    dunce::canonicalize(path).ok().filter(|p| disk(p))
}

fn directory(path: &Path) -> Option<PathBuf> {
    canonical(path).filter(|p| p.is_dir())
}

fn exe(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn executable(path: &Path) -> Option<PathBuf> {
    if !exe(path) {
        return None;
    }
    canonical(path).filter(|p| exe(p) && p.is_file())
}

fn native(path: &Path) -> bool {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut kind = 0;
    // SAFETY: wide is terminated and kind is a writable DWORD.
    let ok = unsafe { GetBinaryTypeW(wide.as_ptr(), &mut kind) };
    // SCS_32BIT_BINARY or SCS_64BIT_BINARY.
    ok != 0 && matches!(kind, 0 | 6)
}

impl Lookup {
    pub fn disabled(&self) -> Resolved {
        Resolved {
            cwd: self
                .record
                .cwd
                .clone()
                .unwrap_or_else(|| self.saved.clone()),
            image: None,
            reason: Some("Program resume requires a non-elevated local server.".into()),
            files: None,
        }
    }
}

fn resolve_image(program: &str, search: Option<&str>) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() {
        return executable(path);
    }
    if program.is_empty()
        || program.ends_with(['.', ' '])
        || program.contains(['/', '\\', ':', '"', '\0'])
    {
        return None;
    }
    let name = if path.extension().is_none() {
        path.with_extension("exe")
    } else {
        path.to_owned()
    };
    std::env::split_paths(search?)
        .filter(|dir| disk(dir))
        .find_map(|dir| executable(&dir.join(&name)))
}

/// Pin the configured executable across spawn. Check the process image once,
/// while the pane root handle is pinned, never from a subsequent report.
pub(in crate::session_server) struct ShellImage(PathBuf, Identity);

impl ShellImage {
    pub(in crate::session_server) fn configured(
        command: &[String],
        search: Option<&str>,
    ) -> Option<Self> {
        use crate::session_server::shell_job::{self, Shell};
        let name = match shell_job::supported(command)? {
            Shell::Nu => "nu.exe",
            Shell::Pwsh => "pwsh.exe",
        };
        let image = resolve_image(&command[0], search)?;
        if !image.file_name()?.to_str()?.eq_ignore_ascii_case(name) {
            return None;
        }
        let file = Identity::read(&image, OpenFor::Launch)?;
        Some(Self(image, file))
    }

    pub(in crate::session_server) fn matches(&self, actual: &Path) -> bool {
        executable(actual).is_some_and(|image| {
            image == self.0 && Identity::read(&image, OpenFor::Launch).as_ref() == Some(&self.1)
        })
    }
}

impl Lookup {
    fn image(&self) -> Option<PathBuf> {
        resolve_image(self.record.argv.first()?, self.path.as_deref())
    }

    fn directory(&self) -> Option<PathBuf> {
        let reported = self.record.cwd.as_deref().and_then(directory);
        if self.record.cwd_source == CwdSource::Reported {
            return reported;
        }
        reported
            .or_else(|| directory(&self.saved))
            .or_else(|| directory(&self.default))
    }

    pub fn resolve(&self) -> Resolved {
        self.resolve_for(OpenFor::Launch)
    }

    pub fn for_prompt(&self) -> Resolved {
        self.resolve_for(OpenFor::Prompt)
    }

    fn resolve_for(&self, purpose: OpenFor) -> Resolved {
        let cwd = self.directory();
        let image = self.image().filter(|path| native(path));
        let files = image
            .as_deref()
            .zip(cwd.as_deref())
            .and_then(|(path, dir)| {
                Some(Arc::new((
                    Identity::read(path, purpose)?,
                    Identity::read(dir, OpenFor::Directory)?,
                )))
            });
        let reason = if cwd.is_none() {
            Some("The working directory is unavailable.")
        } else if image.is_none() {
            Some("No local executable was found.")
        } else if files.is_none() {
            Some("Cannot verify the executable or working directory.")
        } else {
            None
        };
        Resolved {
            image: image.filter(|_| files.is_some()),
            cwd: cwd.unwrap_or_else(|| {
                self.record
                    .cwd
                    .clone()
                    .unwrap_or_else(|| self.default.clone())
            }),
            reason: reason.map(str::to_owned),
            files,
        }
    }
}

impl Resolved {
    pub fn unchanged(&self, lookup: &Lookup) -> bool {
        self.pin_for_launch(lookup).is_some()
    }

    /// Acquire the launch handles before comparing with the displayed files.
    /// Keep them in the plan through the durable claim and process creation.
    pub fn pin_for_launch(&self, lookup: &Lookup) -> Option<Self> {
        if self.reason.is_some() || self.files.is_none() {
            return None;
        }
        let current = lookup.resolve();
        (self.files == current.files && self.image == current.image && self.cwd == current.cwd)
            .then_some(current)
    }

    /// Provenance is independent from authorization to run the proposed arguments.
    pub(super) fn candidate_image(&self, lookup: &Lookup) -> Option<&PathBuf> {
        let image = self.image.as_ref()?;
        let record = &lookup.record;
        let verified = &record.verification_summary;
        (!record.confirm
            && record.exit_state == ExitState::Running
            && matches!(
                (record.owner_kind, verified.relationship),
                (OwnerKind::Root, Relationship::Root)
                    | (OwnerKind::Job, Relationship::DirectShellChild)
            )
            && executable(&verified.image).as_ref() == Some(image))
        .then_some(image)
    }

    pub fn allowed(&self, lookup: &Lookup, rules: &[ProgramRule]) -> bool {
        let Some(image) = self.candidate_image(lookup) else {
            return false;
        };
        let record = &lookup.record;
        rules.iter().any(|rule| {
            executable(Path::new(&rule.image)).as_ref() == Some(image)
                && directory(Path::new(&rule.cwd_under))
                    .is_some_and(|base| self.cwd.starts_with(base))
                && record
                    .argv
                    .get(1..)
                    .is_some_and(|args| matches_args(args, &rule.args))
        })
    }
}

fn matches_args(args: &[String], patterns: &[ProgramArgument]) -> bool {
    args.len() == patterns.len()
        && args
            .iter()
            .zip(patterns)
            .all(|(arg, pattern)| match pattern {
                ProgramArgument::Literal(expected) => arg == expected,
                ProgramArgument::Uuid => arg.len() == 36 && uuid::Uuid::try_parse(arg).is_ok(),
            })
}
