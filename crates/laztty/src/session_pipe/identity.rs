use super::{Access, PeerImage, Scope, build::sha256};
use crate::lock_or_recover;
use anyhow::{Context, Result, ensure};
#[cfg(feature = "server")]
use laztty_win_ipc::security::SecurityDescriptor;
use laztty_win_ipc::{process::ProcessQuery, security::ProcessToken};
use std::{
    collections::HashMap,
    fs::File,
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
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
        Self::from_token(ProcessToken::current().context("open the Windows process token")?)
    }

    fn from_token(token: ProcessToken) -> Result<Self> {
        Ok(Self {
            user: token.user_sid().context("query the Windows token user")?,
            logon: token
                .logon_sid()
                .context("query the Windows token logon SID")?,
            integrity: token
                .integrity_sid()
                .context("query the Windows token integrity level")?,
        })
    }

    pub(super) fn check_peer(
        &self,
        pid: u32,
        scope: Scope,
        expected: PeerImage<'_>,
    ) -> Result<(Access, Option<Arc<File>>)> {
        let process = ProcessQuery::open(pid).context("open the session pipe peer process")?;
        let peer = Self::from_token(process.token().context("open the Windows process token")?)?;
        let access = self.access_to(&peer, scope)?;
        let kept = match expected {
            PeerImage::Logon => {
                ensure!(scope == Scope::Logon, "wrong endpoint scope");
                None
            }
            PeerImage::Split(runtime, role) => {
                let image = process.image_path()?;
                Some(runtime.pin_peer(Path::new(&image), role)?)
            }
            PeerImage::Signed { role, generation } => {
                ensure!(
                    scope == Scope::Logon && access == Access::Owner,
                    "control requires the same local logon"
                );
                let image = process.image_path()?;
                let runtime = laztty_win_ipc::package::PinnedRuntime::installed(
                    Path::new(&image),
                    role,
                    super::build::pins(),
                )?;
                require_control_generation(generation, runtime.manifest().generation())?;
                None
            }
            PeerImage::Legacy(build) => {
                let image = process
                    .image_path()
                    .context("query the session pipe peer's executable path")?;

                if scope == Scope::Logon {
                    let file = laztty_win_ipc::package::pin_file(Path::new(&image))?;
                    ensure!(sha256(&file)? == build, "legacy generation image mismatch");
                } else {
                    let file =
                        File::open(&image).context("open the session pipe peer's executable")?;
                    ensure!(
                        cached_sha256(Path::new(&image), file)? == build,
                        "the SSH-shared session pipe peer is from a different laztty build"
                    );
                }
                None
            }
        };
        Ok((access, kept))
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

    #[cfg(feature = "server")]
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

fn require_control_generation(requested: Option<&str>, authenticated: &str) -> Result<()> {
    ensure!(
        requested.is_none_or(|expected| authenticated == expected),
        "wrong control generation"
    );
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_win_ipc::security::{SidString, checked};
    use windows_sys::Win32::Security::PSID;

    unsafe fn sid_string(sid: PSID) -> Result<String> {
        // SAFETY: Caller guarantees `sid` is a valid readable `PSID` for this call.
        let text =
            unsafe { SidString::new(sid) }.context("convert the Windows token SID to text")?;
        Ok(text.to_utf8()?)
    }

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
    fn ssh_peer_must_match_the_executable_even_when_its_token_matches() -> Result<()> {
        let identity = Identity::current()?;
        let pid = std::process::id();
        let build = crate::session_pipe::build_id()?;
        let access = identity
            .check_peer(pid, Scope::SshShare, PeerImage::Legacy(&build))?
            .0;
        assert_eq!(access, identity.access_to(&identity, Scope::SshShare)?);
        assert_eq!(
            identity
                .check_peer(pid, Scope::Logon, PeerImage::Legacy(&build))?
                .0,
            Access::Owner
        );
        assert!(
            identity
                .check_peer(pid, Scope::Logon, PeerImage::Legacy("wrong"))
                .is_err()
        );

        let other_build = format!("other-{build}");
        let error = identity
            .check_peer(pid, Scope::SshShare, PeerImage::Legacy(&other_build))
            .unwrap_err();
        assert!(error.to_string().contains("different laztty build"));
        Ok(())
    }

    #[test]
    fn the_signed_control_peer_requires_the_actual_local_logon_identity() -> Result<()> {
        let pid = std::process::id();
        let expect = || PeerImage::Signed {
            role: crate::session_pipe::Role::Client,
            generation: None,
        };
        for change in ["user", "integrity", "logon"] {
            let mut boundary = Identity::current()?;
            match change {
                "user" => boundary.user = "test-different-user".into(),
                "integrity" => boundary.integrity = "test-different-integrity".into(),
                "logon" => boundary.logon = Some("test-different-logon".into()),
                _ => unreachable!(),
            }
            let error = boundary
                .check_peer(pid, Scope::Logon, expect())
                .unwrap_err();
            assert!(error.to_string().contains(change), "{error}");
        }
        let error = Identity::current()?
            .check_peer(pid, Scope::SshShare, expect())
            .unwrap_err();
        assert_eq!(error.to_string(), "control requires the same local logon");
        Ok(())
    }

    #[test]
    fn signed_control_rejects_a_different_requested_generation() {
        let authenticated = "a".repeat(64);
        let requested = format!("{}b", "a".repeat(63));
        assert!(require_control_generation(Some(&authenticated), &authenticated).is_ok());
        let error = require_control_generation(Some(&requested), &authenticated).unwrap_err();
        assert_eq!(error.to_string(), "wrong control generation");
        // The accepting server authenticates the caller's image but does not
        // require the caller to be built from its own generation.
        assert!(require_control_generation(None, &authenticated).is_ok());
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
