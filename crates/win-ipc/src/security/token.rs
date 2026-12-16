//! Query-only process tokens. Resolve SIDs before dropping the buffer that owns them.
use super::{SidString, checked, sid_to_utf8, win_error};
use std::{
    io,
    mem::{size_of, size_of_val},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, HANDLE},
    Security::{
        GetTokenInformation, PSID, TOKEN_ELEVATION, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIntegrityLevel,
        TokenLogonSid, TokenUser,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub struct ProcessToken(OwnedHandle);

impl ProcessToken {
    pub fn current() -> io::Result<Self> {
        // SAFETY: The current-process pseudo-handle is always valid and never owned.
        unsafe { Self::from_process(GetCurrentProcess()) }
    }

    pub(crate) fn open(process: &OwnedHandle) -> io::Result<Self> {
        // SAFETY: The process handle stays live for the token query.
        unsafe { Self::from_process(process.as_raw_handle()) }
    }

    /// # Safety
    ///
    /// The process handle must be valid throughout the call.
    unsafe fn from_process(process: HANDLE) -> io::Result<Self> {
        let mut token = ptr::null_mut();
        // SAFETY: Caller guarantees `process` is a valid handle; `token` is a valid out-pointer.
        checked(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
        // SAFETY: `OpenProcessToken` succeeded and initialized `token` as an owned handle.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(token) }))
    }

    pub fn user_sid(&self) -> io::Result<String> {
        let buffer = token_information(&self.0, TokenUser)?;
        let sid = user_pointer(&buffer)?;
        // SAFETY: TokenUser returned a SID backed by the live buffer.
        unsafe { copy_sid(sid) }
    }

    pub fn integrity_sid(&self) -> io::Result<String> {
        let buffer = token_information(&self.0, TokenIntegrityLevel)?;
        // SAFETY: The aligned TokenIntegrityLevel result includes the label and its
        // SID; both stay live through conversion.
        unsafe { copy_sid((*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid) }
    }

    pub fn logon_sid(&self) -> io::Result<Option<String>> {
        let Some(buffer) = logon_groups(token_information(&self.0, TokenLogonSid))? else {
            return Ok(None);
        };
        let Some(sid) = logon_pointer(&buffer)? else {
            return Ok(None);
        };
        // SAFETY: The single logon group and its SID belong to the live TokenLogonSid buffer.
        unsafe { copy_sid(sid).map(Some) }
    }

    pub fn elevated(&self) -> io::Result<bool> {
        let info = token_information(&self.0, TokenElevation).map_err(io::Error::other)?;
        // SAFETY: GetTokenInformation populated this word-aligned buffer with TOKEN_ELEVATION.
        Ok(unsafe { (*info.as_ptr().cast::<TOKEN_ELEVATION>()).TokenIsElevated != 0 })
    }
}

/// # Safety
/// The SID must be readable until the conversion finishes.
unsafe fn copy_sid(sid: PSID) -> io::Result<String> {
    // SAFETY: The caller keeps the SID storage alive while Windows copies the SID.
    let text = unsafe { SidString::new(sid) }?;
    sid_to_utf8(&text)
}

fn user_pointer(user: &[usize]) -> io::Result<PSID> {
    if size_of_val(user) < size_of::<TOKEN_USER>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token user buffer is too small",
        ));
    }
    // SAFETY: The word-aligned buffer covers TOKEN_USER. Read the pointer, not its target.
    let user = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
    if user.User.Sid.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token user has no SID",
        ));
    }
    Ok(user.User.Sid)
}

// A network logon can lack a logon SID. Other errors must reject the query.
fn logon_groups(
    result: Result<Vec<usize>, TokenInformationError>,
) -> io::Result<Option<Vec<usize>>> {
    match result.map_err(io::Error::from) {
        Err(error) if win_error(&error, ERROR_NOT_FOUND) => Ok(None),
        result => result.map(Some),
    }
}

fn logon_pointer(buffer: &[usize]) -> io::Result<Option<PSID>> {
    // GroupCount is the leading DWORD. A zero-count result need not contain Groups[0].
    if buffer.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing Windows logon group count",
        ));
    }
    let groups = buffer.as_ptr().cast::<TOKEN_GROUPS>();
    // SAFETY: The buffer contains at least the first DWORD, not necessarily an entire group.
    match unsafe { (&raw const (*groups).GroupCount).read() } {
        0 => Ok(None),
        1 if size_of_val(buffer) >= size_of::<TOKEN_GROUPS>() => {
            // SAFETY: The word-aligned buffer includes one complete group. Read only its pointer.
            let sid = unsafe { (*groups).Groups[0].Sid };
            if sid.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "missing Windows logon SID",
                ));
            }
            Ok(Some(sid))
        }
        1 => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short Windows logon group",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the process has multiple Windows logon SIDs",
        )),
    }
}

#[derive(Debug, thiserror::Error)]
enum TokenInformationError {
    #[error("query token information size: {0}")]
    Size(#[source] io::Error),
    #[error("read token information: {0}")]
    Read(#[source] io::Error),
}

fn token_information(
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

impl From<TokenInformationError> for io::Error {
    fn from(error: TokenInformationError) -> Self {
        match error {
            TokenInformationError::Size(error) | TokenInformationError::Read(error) => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[test]
    fn only_missing_logon_group_is_optional() {
        for stage in [TokenInformationError::Size, TokenInformationError::Read] {
            let missing = stage(io::Error::from_raw_os_error(ERROR_NOT_FOUND as i32));
            assert!(logon_groups(Err(missing)).unwrap().is_none());
            let denied = stage(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
            let error = logon_groups(Err(denied)).unwrap_err();
            assert!(win_error(&error, ERROR_ACCESS_DENIED));
        }
        assert!(logon_pointer(&[]).is_err());
        assert!(logon_pointer(&[0]).unwrap().is_none());
        assert!(logon_pointer(&[1]).is_err());
        assert!(logon_pointer(&[2]).is_err());
        let mut null_sid = vec![0usize; size_of::<TOKEN_GROUPS>().div_ceil(size_of::<usize>())];
        null_sid[0] = 1;
        assert!(logon_pointer(&null_sid).is_err());
    }

    #[test]
    fn token_buffer_validation_rejects_short_and_missing_sid() {
        let error = user_pointer(&[]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "token user buffer is too small");

        let empty = vec![0usize; size_of::<TOKEN_USER>().div_ceil(size_of::<usize>())];
        let error = user_pointer(&empty).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "token user has no SID");
        assert_eq!(
            super::super::current_user_sid().unwrap(),
            super::super::current_user_sid().unwrap()
        );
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
