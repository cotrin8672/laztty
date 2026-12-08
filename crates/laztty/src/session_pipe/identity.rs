use super::{Access, Scope, build::sha256, checked};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{OsString, c_void},
    fs::File,
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr, slice,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, PSID, SECURITY_ATTRIBUTES, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenLogonSid,
        TokenUser,
    },
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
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
    pub(super) fn current() -> Result<Self> {
        Self::from_process(unsafe { GetCurrentProcess() })
    }

    fn from_process(process: HANDLE) -> Result<Self> {
        let mut token = ptr::null_mut();
        checked(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })
            .context("open the Windows process token")?;
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let user = token_information(&token, TokenUser)?;
        let logon = logon_sid(&token)?;
        let integrity = token_information(&token, TokenIntegrityLevel)?;

        // GetTokenInformation wrote these structures and their SID storage
        // into separate aligned allocations, kept alive through sid_string.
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
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error()).context("open the session pipe peer process");
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let peer = Self::from_process(process.as_raw_handle())?;
        let access = self.access_to(&peer, scope)?;
        if scope == Scope::SshShare {
            let image = image_path(&process)?;
            let file = File::open(image).context("open the session pipe peer's executable")?;
            ensure!(
                sha256(file)? == build,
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

    pub(super) fn security(&self, scope: Scope) -> Result<PipeSecurity> {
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
        let sddl: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = ptr::null_mut();
        checked(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        })
        .context("create the session pipe security descriptor")?;
        Ok(PipeSecurity(LocalAllocation(descriptor)))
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
    match unsafe { (&raw const (*groups).GroupCount).read() } {
        0 => Ok(None),
        1 => unsafe { sid_string((*groups).Groups[0].Sid).map(Some) },
        _ => bail!("the process has multiple Windows logon SIDs"),
    }
}

fn image_path(process: &OwnedHandle) -> Result<OsString> {
    // Win32 extended-length paths have a maximum of 32,767 UTF-16 code units.
    let mut path = vec![0; 32_768];
    let mut length = path.len() as u32;
    checked(unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    })
    .context("query the session pipe peer's executable path")?;
    Ok(OsString::from_wide(&path[..length as usize]))
}

fn token_information(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<usize>> {
    let mut length = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            ptr::null_mut(),
            0,
            &mut length,
        );
    }
    if length == 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("query Windows token information class {class}"));
    }
    let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    })
    .with_context(|| format!("read Windows token information class {class}"))?;
    Ok(buffer)
}

unsafe fn sid_string(sid: PSID) -> Result<String> {
    let mut text = ptr::null_mut();
    checked(unsafe { ConvertSidToStringSidW(sid, &mut text) })
        .context("convert the Windows token SID to text")?;
    let _allocation = LocalAllocation(text.cast());
    // The Windows API returns a null-terminated string allocated by LocalAlloc.
    let mut length = 0;
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    Ok(String::from_utf16(unsafe {
        slice::from_raw_parts(text, length)
    })?)
}

pub(super) struct PipeSecurity(LocalAllocation);

impl PipeSecurity {
    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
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
