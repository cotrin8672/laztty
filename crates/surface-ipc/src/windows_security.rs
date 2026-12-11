//! Windows token and security descriptor operations shared by local IPC endpoints.

use std::{
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr, slice,
    string::FromUtf16Error,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, PSID, SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_QUERY,
    },
    System::Threading::OpenProcessToken,
};

pub fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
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

pub enum TokenInformationError {
    Size(io::Error),
    Read(io::Error),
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

pub struct SecurityDescriptor(LocalAllocation);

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

    /// The descriptor must outlive use of these attributes by Windows.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }
}

pub(crate) struct LocalAllocation(*mut c_void);

#[cfg(test)]
impl LocalAllocation {
    /// Adopt an allocation returned by Windows that must be released with LocalFree.
    pub(crate) unsafe fn from_raw(pointer: *mut c_void) -> Self {
        Self(pointer)
    }
}

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by a Win32 API requiring `LocalFree` and is freed once on drop.
        unsafe { LocalFree(self.0) };
    }
}
