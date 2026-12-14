use super::{Access, Scope, build::sha256, checked};
use anyhow::{Context, Result, bail, ensure};
use laztty_core::lock_or_recover;
use laztty_win_ipc::security::{
    SecurityDescriptor, SidString, TokenInformationError, process_token,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, HANDLE},
    Security::{
        PSID, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_USER,
        TokenIntegrityLevel, TokenLogonSid, TokenUser,
    },
    Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
    System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
};

#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    user: String,
    logon: Option<String>,
    integrity: String,
}

impl Identity {
    pub(super) fn can_persist(&self) -> bool {
        self.integrity == "S-1-16-8192"
    }

    pub(super) fn current() -> Result<Self> {
        // SAFETY: `GetCurrentProcess` returns the always-valid current-process pseudo-handle.
        Self::from_process(unsafe { GetCurrentProcess() })
    }

    fn from_process(process: HANDLE) -> Result<Self> {
        // SAFETY: Caller keeps `process` alive through the token query.
        let token = unsafe { process_token(process) }.context("open the Windows process token")?;
        let user = token_information(&token, TokenUser)?;
        let logon = logon_sid(&token)?;
        let integrity = token_information(&token, TokenIntegrityLevel)?;

        // GetTokenInformation wrote these structures and their SID storage
        // SAFETY: `user` and `integrity` are `usize`-aligned buffers populated by `GetTokenInformation` and live through `sid_string`.
        unsafe {
            Ok(Self {
                user: sid_string((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)?,
                logon,
                integrity: sid_string(
                    (*integrity.as_ptr().cast::<TOKEN_MANDATORY_LABEL>())
                        .Label
                        .Sid,
                )?,
            })
        }
    }

    pub(super) fn check_peer(&self, pid: u32, scope: Scope, build: &str) -> Result<Access> {
        // SAFETY: `OpenProcess` takes only value arguments and its null return is checked below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error()).context("open the session pipe peer process");
        }
        // SAFETY: `process` was verified non-null and is uniquely owned from `OpenProcess`.
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let peer = Self::from_process(process.as_raw_handle())?;
        let access = self.access_to(&peer, scope)?;
        if scope == Scope::SshShare {
            let image = image_path(&process)?;
            let file = File::open(&image).context("open the session pipe peer's executable")?;
            ensure!(
                cached_sha256(Path::new(&image), file)? == build,
                "the SSH-shared session pipe peer is from a different laztty build"
            );
        }
        Ok(access)
    }

    fn access_to(&self, peer: &Self, scope: Scope) -> Result<Access> {
        ensure!(
            self.user == peer.user && self.integrity == peer.integrity,
            "the session pipe peer has a different Windows user or integrity level"
        );
        if self.logon.is_some() && self.logon == peer.logon {
            Ok(Access::Owner)
        } else {
            ensure!(
                scope == Scope::SshShare,
                "the session pipe peer has a different Windows logon SID"
            );
            Ok(Access::Guest)
        }
    }

    pub(super) fn pipe_scope(&self, scope: Scope) -> Result<String> {
        let fields = match scope {
            Scope::Logon => format!(
                "{}\0{}\0{}",
                self.user,
                self.require_logon()?,
                self.integrity
            ),
            Scope::SshShare => format!("{}\0{}", self.user, self.integrity),
        };
        sha256(fields.as_bytes())
    }

    fn require_logon(&self) -> Result<&str> {
        self.logon
            .as_deref()
            .context("the process has no Windows logon SID")
    }

    pub(super) fn security(&self, scope: Scope) -> Result<SecurityDescriptor> {
        let mut sddl = format!("D:P(A;;GA;;;{})", self.require_logon()?);
        if scope == Scope::SshShare {
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_READ_DATA, FILE_WRITE_DATA, SYNCHRONIZE,
            };
            // Other logons can open the client end, but only the owner's
            // logon can create server instances.
            let client_rights = FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE;
            sddl.push_str(&format!("(A;;{client_rights:#x};;;{})", self.user));
        }
        sddl.push_str(&format!("S:(ML;;NWNR;;;{})", self.integrity));
        SecurityDescriptor::from_sddl(&sddl).context("create the session pipe security descriptor")
    }
}

fn logon_sid(token: &OwnedHandle) -> Result<Option<String>> {
    let buffer = match token_information(token, TokenLogonSid) {
        Ok(groups) => groups,
        // Tokens from network logons can omit this group.
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.raw_os_error() == Some(ERROR_NOT_FOUND as i32)) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    // GroupCount is the leading DWORD. Only read the first SID when the
    // kernel reports an entry in the variable-length TOKEN_GROUPS buffer.
    let groups = buffer.as_ptr().cast::<TOKEN_GROUPS>();
    // SAFETY: `buffer` is aligned for `TOKEN_GROUPS` and populated by `GetTokenInformation(TokenLogonSid)`.
    match unsafe { (&raw const (*groups).GroupCount).read() } {
        0 => Ok(None),
        // SAFETY: `GroupCount == 1` guarantees `Groups[0].Sid` is initialized and valid for `buffer`'s lifetime.
        1 => unsafe { sid_string((*groups).Groups[0].Sid).map(Some) },
        _ => bail!("the process has multiple Windows logon SIDs"),
    }
}

/// Digest of a peer executable, reused while its identity, length and
/// modification time stay the same.
pub(super) fn cached_sha256(path: &Path, file: File) -> Result<String> {
    let stamp = file_stamp(&file);
    if let Some(stamp) = stamp
        && let Some((cached_stamp, hash)) = lock_or_recover(sha256_cache()).get(path)
        && *cached_stamp == stamp
    {
        return Ok(hash.clone());
    }
    let hash = sha256(file)?;
    if let Some(stamp) = stamp {
        let mut cache = lock_or_recover(sha256_cache());
        // Executables are a small fixed set; the cap only bounds stranger paths.
        if cache.len() >= 16 && !cache.contains_key(path) {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (stamp, hash.clone()));
    }
    Ok(hash)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    volume: u32,
    index: u64,
}

fn file_stamp(file: &File) -> Option<FileStamp> {
    let metadata = file.metadata().ok()?;
    let modified = metadata.modified().ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` is an open handle and `info` is a valid out-pointer.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return None;
    }
    Some(FileStamp {
        len: metadata.len(),
        modified,
        volume: info.dwVolumeSerialNumber,
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

type ExeDigestCache = Mutex<HashMap<PathBuf, (FileStamp, String)>>;

fn sha256_cache() -> &'static ExeDigestCache {
    static CACHE: OnceLock<ExeDigestCache> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub(crate) fn image_path(process: &OwnedHandle) -> Result<OsString> {
    // Win32 extended-length paths have a maximum of 32,767 UTF-16 code units.
    let mut path = vec![0; 32_768];
    let mut length = path.len() as u32;
    // SAFETY: `process` is a live handle and `path` has `length` UTF-16 elements of writable space.
    checked(unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    })
    .context("query the session pipe peer's executable path")?;
    Ok(OsString::from_wide(&path[..length as usize]))
}

fn token_information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<usize>> {
    match laztty_win_ipc::security::token_information(token, class) {
        Ok(buffer) => Ok(buffer),
        Err(TokenInformationError::Size(error)) => {
            Err(error).with_context(|| format!("query Windows token information class {class}"))
        }
        Err(TokenInformationError::Read(error)) => {
            Err(error).with_context(|| format!("read Windows token information class {class}"))
        }
    }
}

unsafe fn sid_string(sid: PSID) -> Result<String> {
    // SAFETY: Caller guarantees `sid` is a valid readable `PSID` for this call.
    let text = unsafe { SidString::new(sid) }.context("convert the Windows token SID to text")?;
    Ok(text.to_utf8()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(user: &str, logon: &str, integrity: &str) -> Identity {
        Identity {
            user: user.into(),
            logon: Some(logon.into()),
            integrity: integrity.into(),
        }
    }

    #[test]
    fn workspace_storage_is_limited_to_medium_integrity() {
        for (level, expected) in [
            (4096, false),
            (8192, true),
            (8448, false),
            (12288, false),
            (16384, false),
        ] {
            assert_eq!(
                token("user", "logon", &format!("S-1-16-{level}")).can_persist(),
                expected
            );
        }
    }

    #[test]
    fn pipe_descriptors_encode_each_scope_and_the_integrity_label() {
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::GENERIC_ALL,
            Security::{
                ACCESS_ALLOWED_ACE, GetAce, GetSecurityDescriptorControl,
                GetSecurityDescriptorDacl, GetSecurityDescriptorSacl, SE_DACL_PROTECTED,
                SYSTEM_MANDATORY_LABEL_ACE,
            },
            Storage::FileSystem::{FILE_READ_DATA, FILE_WRITE_DATA, SYNCHRONIZE},
        };

        let owner = token("S-1-5-21-1000-2000-3000-4000", "S-1-5-5-2-3", "S-1-16-8192");
        for scope in [Scope::Logon, Scope::SshShare] {
            let security = owner.security(scope).unwrap();
            let ptr = security.attributes().lpSecurityDescriptor;
            let (mut control, mut revision) = (0, 0);
            let (mut present, mut defaulted, mut acl, mut ace) = (0, 0, null_mut(), null_mut());
            // Windows owns the descriptor layout and its pointers stay valid
            // SAFETY: `ptr` is owned by `security` and remains valid until `security` drops after these reads.
            unsafe {
                checked(GetSecurityDescriptorControl(
                    ptr,
                    &mut control,
                    &mut revision,
                ))
                .unwrap();
                assert_ne!(control & SE_DACL_PROTECTED, 0);
                checked(GetSecurityDescriptorDacl(
                    ptr,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                ))
                .unwrap();
                assert_ne!(present, 0);
                assert!(!acl.is_null());
                assert_eq!((*acl).AceCount, if scope == Scope::Logon { 1 } else { 2 });
                let allow = |index, sid, mask| {
                    let mut ace = null_mut();
                    checked(GetAce(acl, index, &mut ace)).unwrap();
                    let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                    assert_eq!((*ace).Header.AceType, 0); // ACCESS_ALLOWED_ACE_TYPE
                    assert_eq!((*ace).Mask, mask);
                    assert_eq!(sid_string((&raw mut (*ace).SidStart).cast()).unwrap(), sid);
                };
                allow(0, "S-1-5-5-2-3", GENERIC_ALL);
                if scope == Scope::SshShare {
                    allow(
                        1,
                        "S-1-5-21-1000-2000-3000-4000",
                        FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE,
                    );
                }
                checked(GetSecurityDescriptorSacl(
                    ptr,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                ))
                .unwrap();
                assert_ne!(present, 0);
                assert!(!acl.is_null());
                assert_eq!((*acl).AceCount, 1);
                checked(GetAce(acl, 0, &mut ace)).unwrap();
                let ace = ace.cast::<SYSTEM_MANDATORY_LABEL_ACE>();
                assert_eq!((*ace).Header.AceType, 17); // SYSTEM_MANDATORY_LABEL_ACE_TYPE
                assert_eq!((*ace).Mask, 3); // NO_WRITE_UP | NO_READ_UP
                assert_eq!(
                    sid_string((&raw mut (*ace).SidStart).cast()).unwrap(),
                    "S-1-16-8192"
                );
            }
        }
    }

    #[test]
    fn executable_digest_is_cached_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("laztty.exe");
        std::fs::write(&path, b"first").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let first = cached_sha256(&path, File::open(&path).unwrap()).unwrap();
        assert_eq!(first, sha256(&b"first"[..]).unwrap());

        // Same path, length and modification time: the cached digest is reused.
        std::fs::write(&path, b"other").unwrap();
        set_modified(&path, modified);
        assert_eq!(
            cached_sha256(&path, File::open(&path).unwrap()).unwrap(),
            first
        );

        // A changed modification time invalidates the entry.
        set_modified(&path, modified + std::time::Duration::from_secs(60));
        let second = cached_sha256(&path, File::open(&path).unwrap()).unwrap();
        assert_eq!(second, sha256(&b"other"[..]).unwrap());
        assert_ne!(second, first);

        // Replacing the file with a distinct inode/file index also invalidates even with matching mtime.
        let replacement = dir.path().join("replacement.exe");
        std::fs::write(&replacement, b"third").unwrap();
        set_modified(&replacement, modified + std::time::Duration::from_secs(60));
        std::fs::rename(&replacement, &path).unwrap();
        let third = cached_sha256(&path, File::open(&path).unwrap()).unwrap();
        assert_eq!(third, sha256(&b"third"[..]).unwrap());
    }

    fn set_modified(path: &Path, modified: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    #[test]
    fn ssh_share_admits_another_logon_as_guest_only_for_the_same_user_and_integrity() {
        let desktop = token("user", "desktop", "medium");
        let ssh = token("user", "ssh", "medium");
        assert_eq!(
            desktop.access_to(&desktop, Scope::SshShare).unwrap(),
            Access::Owner
        );
        assert_eq!(
            desktop.access_to(&ssh, Scope::SshShare).unwrap(),
            Access::Guest
        );
        assert!(desktop.access_to(&ssh, Scope::Logon).is_err());
        assert_ne!(
            desktop.pipe_scope(Scope::Logon).unwrap(),
            ssh.pipe_scope(Scope::Logon).unwrap()
        );
        assert_eq!(
            desktop.pipe_scope(Scope::SshShare).unwrap(),
            ssh.pipe_scope(Scope::SshShare).unwrap()
        );
        for foreign in [
            token("other", "ssh", "medium"),
            token("user", "ssh", "high"),
        ] {
            assert!(desktop.access_to(&foreign, Scope::SshShare).is_err());
            assert_ne!(
                desktop.pipe_scope(Scope::SshShare).unwrap(),
                foreign.pipe_scope(Scope::SshShare).unwrap()
            );
        }

        let mut network_token = token("user", "unused", "medium");
        network_token.logon = None;
        assert_eq!(
            desktop.access_to(&network_token, Scope::SshShare).unwrap(),
            Access::Guest
        );
        assert_eq!(
            desktop.pipe_scope(Scope::SshShare).unwrap(),
            network_token.pipe_scope(Scope::SshShare).unwrap()
        );
        assert!(network_token.pipe_scope(Scope::Logon).is_err());
        assert!(network_token.security(Scope::SshShare).is_err());
    }
}
