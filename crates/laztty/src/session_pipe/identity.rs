use super::{build::sha256, checked};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr, slice,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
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
    },
};

#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    user: String,
    logon: String,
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
        let logon = token_information(&token, TokenLogonSid)?;
        let integrity = token_information(&token, TokenIntegrityLevel)?;

        // GetTokenInformation wrote these structures and their SID storage
        // into separate aligned allocations, kept alive through sid_string.
        unsafe {
            let groups = &*logon.as_ptr().cast::<TOKEN_GROUPS>();
            ensure!(
                groups.GroupCount == 1,
                "the process has no unambiguous Windows logon SID"
            );
            Ok(Self {
                user: sid_string((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)?,
                logon: sid_string(groups.Groups[0].Sid)?,
                integrity: sid_string(
                    (*integrity.as_ptr().cast::<TOKEN_MANDATORY_LABEL>())
                        .Label
                        .Sid,
                )?,
            })
        }
    }

    pub(super) fn check_peer(&self, pid: u32) -> Result<()> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(std::io::Error::last_os_error())
                .context("open the session pipe peer process");
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        ensure!(
            Self::from_process(process.as_raw_handle())? == *self,
            "the session pipe peer has a different Windows user, logon, or integrity level"
        );
        Ok(())
    }

    pub(super) fn pipe_scope(&self) -> Result<String> {
        let fields = format!("{}\0{}\0{}", self.user, self.logon, self.integrity);
        sha256(fields.as_bytes())
    }

    pub(super) fn security(&self) -> Result<PipeSecurity> {
        // A user can have several simultaneous logons. Access is granted to
        // this logon SID, with a no-read/write-up integrity label on the pipe.
        let sddl: Vec<_> = format!(
            "D:P(A;;GA;;;{})S:(ML;;NWNR;;;{})",
            self.logon, self.integrity
        )
        .encode_utf16()
        .chain([0])
        .collect();
        let mut descriptor = ptr::null_mut();
        checked(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        })
        .context("create the logon-scoped session pipe security descriptor")?;
        Ok(PipeSecurity(LocalAllocation(descriptor)))
    }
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
    ensure!(
        length != 0,
        "Windows token information class {class} did not report a buffer size"
    );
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
