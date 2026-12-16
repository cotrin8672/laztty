//! Windows token and security descriptor operations shared by local IPC endpoints.

mod storage;
pub use storage::{
    create_private_file, ensure_private_directory, open_private_lock, verify_private_directory,
    verify_private_file, verify_user_directory,
};

use std::{
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr, slice,
    string::FromUtf16Error,
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, PSID, SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn win_error(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

/// # Safety
///
/// The process handle must be valid throughout the call.
pub unsafe fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: Caller guarantees `process` is a valid handle; `token` is a valid out-pointer.
    checked(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    // SAFETY: `OpenProcessToken` succeeded and initialized `token` as an owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

#[derive(Debug, thiserror::Error)]
pub enum TokenInformationError {
    #[error("query token information size: {0}")]
    Size(#[source] io::Error),
    #[error("read token information: {0}")]
    Read(#[source] io::Error),
}

pub fn token_information(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
) -> Result<Vec<usize>, TokenInformationError> {
    let mut length = 0;
    // SAFETY: `token` is a valid owned handle; null buffer with length 0 queries the required size.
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
        return Err(TokenInformationError::Size(io::Error::last_os_error()));
    }
    let mut buffer = vec![0; (length as usize).div_ceil(size_of::<usize>())];
    // SAFETY: `buffer` has at least `length` bytes of writable capacity for `GetTokenInformation`.
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    })
    .map_err(TokenInformationError::Read)?;
    Ok(buffer)
}

pub struct SidString(LocalAllocation);

impl SidString {
    /// # Safety
    ///
    /// The SID must be valid and readable until this call returns.
    pub unsafe fn new(sid: PSID) -> io::Result<Self> {
        let mut text = ptr::null_mut();
        // SAFETY: Caller guarantees `sid` is valid and readable; `text` receives a `LocalAlloc` string.
        checked(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
        Ok(Self(LocalAllocation(text.cast())))
    }

    pub fn to_utf8(&self) -> Result<String, FromUtf16Error> {
        // ConvertSidToStringSidW returns a null-terminated UTF-16 allocation.
        let text = self.0.0.cast::<u16>();
        let mut length = 0;
        // SAFETY: `ConvertSidToStringSidW` returns a valid null-terminated UTF-16 buffer owned by `self`.
        while unsafe { *text.add(length) } != 0 {
            length += 1;
        }
        // SAFETY: `text` is valid and non-null for `length` UTF-16 units before the null terminator.
        String::from_utf16(unsafe { slice::from_raw_parts(text, length) })
    }
}

pub fn current_user_sid() -> io::Result<String> {
    static SID: OnceLock<String> = OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle.
    let token = unsafe { process_token(GetCurrentProcess()) }?;
    let user = token_information(&token, TokenUser).map_err(|error| match error {
        TokenInformationError::Size(error) | TokenInformationError::Read(error) => error,
    })?;
    let sid = sid_from_token_buffer(&user)?;
    let _ = SID.set(sid.clone());
    Ok(sid)
}

fn sid_from_token_buffer(user: &[usize]) -> io::Result<String> {
    if user.len().saturating_mul(size_of::<usize>()) < size_of::<TOKEN_USER>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token user buffer is too small",
        ));
    }
    // SAFETY: The buffer is large enough for TOKEN_USER and remains live until
    // SidString copies the SID it references.
    let user = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
    if user.User.Sid.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token user has no SID",
        ));
    }
    // SAFETY: The SID pointer points into the live token information buffer.
    let text = unsafe { SidString::new(user.User.Sid) }?;
    sid_to_utf8(&text)
}

fn sid_to_utf8(sid: &SidString) -> io::Result<String> {
    sid.to_utf8()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub struct SecurityDescriptor(LocalAllocation);

// SAFETY: `ConvertStringSecurityDescriptorToSecurityDescriptorW` returns an immutable
// self-relative descriptor allocated on the process heap; it is safe to read concurrently
// across threads and to release via `LocalFree` from any thread on drop.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: `SecurityDescriptor` never mutates its underlying descriptor bytes after creation.
unsafe impl Sync for SecurityDescriptor {}

impl SecurityDescriptor {
    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        let sddl: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: `sddl` is null-terminated UTF-16 and `descriptor` receives a `LocalAlloc` buffer.
        checked(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        })?;
        Ok(Self(LocalAllocation(descriptor)))
    }

    /// Build a protected DACL granting `access` (with SDDL ACE `flags`) solely to the current token user.
    pub fn for_current_user(flags: &str, access: &str) -> io::Result<Self> {
        // A protected DACL granting access to the actual token user works for
        // elevated terminals too, where the default object owner may be a group.
        let sid = current_user_sid()?;
        let sddl = format!("D:P(A;{flags};{access};;;{sid})");
        Self::from_sddl(&sddl)
    }

    /// The descriptor must outlive use of these attributes by Windows.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }
}

/// Create a directory whose protected DACL grants full file access only to the current token user.
pub fn create_private_directory(path: &Path) -> io::Result<()> {
    // Child files (such as AF_UNIX sockets) inherit the user-only ACE.
    let sid = current_user_sid()?;
    let acl = SecurityDescriptor::from_sddl(&format!("O:{sid}D:P(A;OICI;FA;;;{sid})"))?;
    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if path[..path.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: `path` is null-terminated UTF-16 and `acl` remains alive through `CreateDirectoryW`.
    checked(unsafe { CreateDirectoryW(path.as_ptr(), &acl.attributes()) })
}

pub struct LocalAllocation(*mut c_void);

impl LocalAllocation {
    /// Adopt an allocation returned by Windows that must be released with `LocalFree`.
    ///
    /// # Safety
    ///
    /// `pointer` must be null or a valid pointer allocated by a Win32 API that requires `LocalFree`,
    /// and ownership must not be shared elsewhere.
    pub unsafe fn from_raw(pointer: *mut c_void) -> Self {
        Self(pointer)
    }
}

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by a Win32 API requiring `LocalFree` and is freed once on drop.
        unsafe { LocalFree(self.0) };
    }
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support {
    use super::*;
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetFileSecurityW,
        GetSecurityDescriptorDacl,
    };

    pub(super) unsafe fn descriptor_dacl(descriptor: *mut c_void) -> *mut ACL {
        let (mut present, mut defaulted, mut dacl) = (0, 0, ptr::null_mut());
        // SAFETY: Caller guarantees `descriptor` is a valid security descriptor pointer.
        checked(unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        })
        .unwrap();
        assert_ne!(present, 0);
        assert!(!dacl.is_null());
        dacl
    }

    pub(super) unsafe fn assert_single_user_ace(actual: *mut ACL, intended: *mut ACL) {
        // SAFETY: Caller guarantees `actual` and `intended` are valid DACL pointers.
        unsafe {
            assert!(!actual.is_null());
            assert_eq!((*actual).AceCount, 1);
            let ace_sid = |dacl: *mut ACL| {
                let mut ptr = ptr::null_mut();
                checked(GetAce(dacl, 0, &mut ptr)).unwrap();
                let ace = ptr.cast::<ACCESS_ALLOWED_ACE>();
                assert_eq!((*ace).Header.AceType, 0); // ACCESS_ALLOWED_ACE_TYPE
                (&raw mut (*ace).SidStart).cast()
            };
            assert_ne!(EqualSid(ace_sid(intended), ace_sid(actual)), 0);
        }
    }

    /// Check the DACL itself, including inherited permissions on AF_UNIX sockets.
    pub fn assert_single_user_dacl(path: &Path) {
        let acl = SecurityDescriptor::for_current_user("", "GA").unwrap();
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut size = 0;
        // SAFETY: `wide` is null-terminated UTF-16; first call queries required buffer size.
        unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                0,
                &mut size,
            );
            assert!(size > 0);
            let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
            let descriptor = buffer.as_mut_ptr().cast();
            checked(GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                descriptor,
                size,
                &mut size,
            ))
            .unwrap();
            assert_single_user_ace(
                descriptor_dacl(descriptor),
                descriptor_dacl(acl.attributes().lpSecurityDescriptor),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        test_support::{assert_single_user_ace, assert_single_user_dacl, descriptor_dacl},
        *,
    };
    use crate::pipe::create_server;
    use windows_sys::Win32::Security::{
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, GetSecurityDescriptorOwner,
        SE_DACL_PROTECTED,
    };

    #[test]
    fn kernel_pipe_has_protected_single_user_dacl() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let acl = SecurityDescriptor::for_current_user("", "GA").unwrap();
        let path = format!(r"\\.\pipe\laztty-win-ipc-acl-test-{}", std::process::id());
        let pipe = create_server(&path, &acl, true, Some(2)).unwrap();
        // SAFETY: `pipe` is a valid kernel handle; `descriptor` is freed via `LocalAllocation`.
        unsafe {
            let (mut actual, mut descriptor) = (ptr::null_mut(), ptr::null_mut());
            assert_eq!(
                GetSecurityInfo(
                    pipe.as_raw_handle(),
                    SE_KERNEL_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut actual,
                    ptr::null_mut(),
                    &mut descriptor,
                ),
                0
            );
            let _descriptor = LocalAllocation::from_raw(descriptor);
            let (mut control, mut revision) = (0, 0);
            checked(GetSecurityDescriptorControl(
                descriptor,
                &mut control,
                &mut revision,
            ))
            .unwrap();
            assert_ne!(control & SE_DACL_PROTECTED, 0);
            assert_single_user_ace(
                actual,
                descriptor_dacl(acl.attributes().lpSecurityDescriptor),
            );
        }
    }

    #[test]
    fn private_directory_has_single_user_ace() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("private");
        create_private_directory(&dir).unwrap();
        assert_single_user_dacl(&dir);
    }

    #[test]
    fn token_buffer_validation_rejects_short_and_missing_sid() {
        let error = sid_from_token_buffer(&[]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "token user buffer is too small");

        let empty = vec![0usize; size_of::<TOKEN_USER>().div_ceil(size_of::<usize>())];
        let error = sid_from_token_buffer(&empty).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "token user has no SID");
        assert_eq!(current_user_sid().unwrap(), current_user_sid().unwrap());
    }

    #[test]
    fn invalid_sid_utf16_is_reported_as_invalid_data() {
        let descriptor = SecurityDescriptor::from_sddl("O:S-1-5-18").unwrap();
        let mut owner = ptr::null_mut();
        let mut defaulted = 0;
        // SAFETY: descriptor is a valid self-relative security descriptor.
        let ok = unsafe {
            GetSecurityDescriptorOwner(
                descriptor.attributes().lpSecurityDescriptor,
                &mut owner,
                &mut defaulted,
            )
        };
        assert_ne!(ok, 0);
        assert!(!owner.is_null());
        // SAFETY: owner points into the live descriptor.
        let sid = unsafe { SidString::new(owner) }.unwrap();
        // Replace the leading 'S' with an unpaired surrogate while keeping the
        // allocation null-terminated and owned by `sid`.
        // SAFETY: ConvertSidToStringSidW returned a writable UTF-16 allocation.
        unsafe { *sid.0.0.cast::<u16>() = 0xD800 };
        assert!(sid.to_utf8().is_err());
        let error = sid_to_utf8(&sid).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn token_information_error_display_and_source() {
        use std::error::Error;

        let size = TokenInformationError::Size(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "access denied",
        ));
        assert_eq!(
            size.to_string(),
            "query token information size: access denied"
        );
        assert_eq!(
            size.source()
                .and_then(|err| err.downcast_ref::<io::Error>())
                .map(io::Error::kind),
            Some(io::ErrorKind::PermissionDenied)
        );

        let read =
            TokenInformationError::Read(io::Error::new(io::ErrorKind::InvalidData, "short buffer"));
        assert_eq!(read.to_string(), "read token information: short buffer");
        assert_eq!(
            read.source()
                .and_then(|err| err.downcast_ref::<io::Error>())
                .map(io::Error::kind),
            Some(io::ErrorKind::InvalidData)
        );
    }
}
