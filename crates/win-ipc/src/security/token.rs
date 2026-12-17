//! Query-only process tokens. Resolve SIDs before dropping the buffer that owns them.
use super::{SidString, checked, sid_to_utf8, win_error};
use std::{
    io,
    mem::{align_of, offset_of, size_of},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_FOUND, HANDLE},
    Security::{
        GetTokenInformation, IsValidSid, PSID, SID, TOKEN_ELEVATION, TOKEN_GROUPS,
        TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation,
        TokenIntegrityLevel, TokenLogonSid, TokenUser,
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
        token_information(&self.0, TokenUser)?.user_sid()
    }

    pub fn integrity_sid(&self) -> io::Result<String> {
        token_information(&self.0, TokenIntegrityLevel)?.integrity_sid()
    }

    pub fn logon_sid(&self) -> io::Result<Option<String>> {
        optional_logon_sid(token_information(&self.0, TokenLogonSid))
    }

    pub fn elevated(&self) -> io::Result<bool> {
        // TokenElevation is fixed-size. Windows may reject a zero-length probe with ERROR_BAD_LENGTH.
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0;
        // SAFETY: The live token has TOKEN_QUERY and the buffer is a writable TOKEN_ELEVATION.
        checked(unsafe {
            GetTokenInformation(
                self.0.as_raw_handle(),
                TokenElevation,
                (&raw mut elevation).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        })?;
        elevation_result(elevation, returned)
    }
}

// Windows returns pointers into this word-aligned allocation. The accessible extent
// is the reported byte count, never the rounded allocation size.
#[derive(Debug)]
struct TokenBuffer {
    words: Vec<usize>,
    bytes: usize,
}

impl TokenBuffer {
    fn from_probe(status: io::Result<()>, required: u32) -> io::Result<Self> {
        match status {
            Err(error) if win_error(&error, ERROR_INSUFFICIENT_BUFFER) => {}
            Err(error) => return Err(error),
            Ok(()) => return Err(invalid("token size query unexpectedly succeeded")),
        }
        if required == 0 {
            return Err(invalid("empty token information size"));
        }
        let bytes = required as usize;
        let count = bytes.div_ceil(size_of::<usize>());
        let mut words = Vec::new();
        words.try_reserve_exact(count).map_err(io::Error::other)?;
        words.resize(count, 0);
        Ok(Self { words, bytes })
    }

    fn finish(mut self, returned: u32) -> io::Result<Self> {
        if returned == 0 || returned as usize > self.bytes {
            return Err(invalid("invalid token information length"));
        }
        self.bytes = returned as usize;
        Ok(self)
    }

    fn header<T>(&self, short: &'static str) -> io::Result<*const T> {
        const { assert!(align_of::<T>() <= align_of::<usize>()) };
        if self.bytes < size_of::<T>() {
            return Err(invalid(short));
        }
        Ok(self.words.as_ptr().cast())
    }

    fn user_sid(&self) -> io::Result<String> {
        let user = self.header::<TOKEN_USER>("token user buffer is too small")?;
        // SAFETY: The checked header contains the pointer, not necessarily its target.
        let sid = unsafe { (*user).User.Sid };
        self.copy_sid(sid, "token user has no SID")
    }

    fn integrity_sid(&self) -> io::Result<String> {
        let label = self.header::<TOKEN_MANDATORY_LABEL>("short token integrity label")?;
        // SAFETY: The checked header contains the pointer, not necessarily its target.
        let sid = unsafe { (*label).Label.Sid };
        self.copy_sid(sid, "token integrity label has no SID")
    }

    fn logon_sid(&self) -> io::Result<Option<String>> {
        // A zero-count result need not contain Groups[0].
        let count = self.header::<u32>("missing Windows logon group count")?;
        // SAFETY: TOKEN_GROUPS begins with a DWORD, checked above.
        match unsafe { *count } {
            0 => Ok(None),
            1 => {
                let groups = self.header::<TOKEN_GROUPS>("short Windows logon group")?;
                // SAFETY: The checked header contains the first group and its SID pointer.
                let sid = unsafe { (*groups).Groups[0].Sid };
                self.copy_sid(sid, "missing Windows logon SID").map(Some)
            }
            _ => Err(invalid("the process has multiple Windows logon SIDs")),
        }
    }

    fn copy_sid(&self, sid: PSID, missing: &'static str) -> io::Result<String> {
        if sid.is_null() {
            return Err(invalid(missing));
        }
        let base = self.words.as_ptr().cast::<u8>();
        let offset = sid
            .addr()
            .checked_sub(base.addr())
            .ok_or_else(|| invalid("SID outside token information"))?;
        let available = self.bytes.saturating_sub(offset);
        const HEADER: usize = offset_of!(SID, SubAuthority);
        if available < HEADER || !sid.cast::<SID>().is_aligned() {
            return Err(invalid("missing or misaligned SID header"));
        }

        // Use the live allocation's provenance, not the embedded pointer's.
        let data = base.wrapping_add(offset);
        // SAFETY: The count byte is in the fixed header. Don't read a whole SID:
        // its trailing array has a variable number of DWORDs.
        let count = unsafe { *data.add(offset_of!(SID, SubAuthorityCount)) };
        if HEADER + usize::from(count) * size_of::<u32>() > available {
            return Err(invalid("short SID subauthority array"));
        }
        let sid = data.cast_mut().cast();
        // SAFETY: The entire SID, including all subauthorities, is in the response.
        if unsafe { IsValidSid(sid) } == 0 {
            return Err(invalid("invalid Windows token SID"));
        }
        // SAFETY: Windows validated the SID and self owns its storage through conversion.
        let text = unsafe { SidString::new(sid) }?;
        sid_to_utf8(&text)
    }
}

fn optional_logon_sid(
    result: Result<TokenBuffer, TokenInformationError>,
) -> io::Result<Option<String>> {
    match result.map_err(io::Error::from) {
        // A network logon can lack a logon SID. Other errors must reject the query.
        Err(error) if win_error(&error, ERROR_NOT_FOUND) => Ok(None),
        result => result?.logon_sid(),
    }
}

fn elevation_result(elevation: TOKEN_ELEVATION, returned: u32) -> io::Result<bool> {
    if returned as usize != size_of::<TOKEN_ELEVATION>() {
        return Err(invalid("invalid token elevation length"));
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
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
) -> Result<TokenBuffer, TokenInformationError> {
    let mut required = 0;
    // SAFETY: A null buffer with length 0 queries the size for this live token.
    let status = checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            ptr::null_mut(),
            0,
            &mut required,
        )
    });
    let mut buffer =
        TokenBuffer::from_probe(status, required).map_err(TokenInformationError::Size)?;
    let mut returned = 0;
    // SAFETY: The aligned allocation covers the requested byte count.
    checked(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.words.as_mut_ptr().cast(),
            required,
            &mut returned,
        )
    })
    .map_err(TokenInformationError::Read)?;
    buffer.finish(returned).map_err(TokenInformationError::Read)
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

    fn probe() -> io::Result<()> {
        Err(io::Error::from_raw_os_error(
            ERROR_INSUFFICIENT_BUFFER as i32,
        ))
    }

    fn buffer(bytes: usize) -> TokenBuffer {
        TokenBuffer::from_probe(probe(), bytes as u32).unwrap()
    }

    #[test]
    fn only_insufficient_buffer_with_a_size_allows_a_read() {
        assert!(TokenBuffer::from_probe(Ok(()), 4).is_err());
        assert!(TokenBuffer::from_probe(probe(), 0).is_err());
        let denied = io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32);
        let error = TokenBuffer::from_probe(Err(denied), 4).unwrap_err();
        assert!(win_error(&error, ERROR_ACCESS_DENIED));
    }

    #[test]
    fn only_the_returned_byte_count_is_readable() {
        let size = size_of::<TOKEN_USER>();
        assert!(buffer(size).finish(0).is_err());
        assert!(buffer(size + 1).finish((size + 2) as u32).is_err());
        let short = buffer(size).finish((size - 1) as u32).unwrap();
        assert!(short.user_sid().is_err());
    }

    #[test]
    fn elevation_requires_exact_size_and_accepts_any_nonzero_value() {
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let elevation = TOKEN_ELEVATION::default();
        for length in [0, size - 1, size + 1] {
            assert!(elevation_result(elevation, length).is_err());
        }
        for value in [0, 1, 2] {
            let elevation = TOKEN_ELEVATION {
                TokenIsElevated: value,
            };
            assert_eq!(elevation_result(elevation, size).unwrap(), value != 0);
        }
    }

    #[test]
    fn only_missing_logon_group_is_optional() {
        for stage in [TokenInformationError::Size, TokenInformationError::Read] {
            let missing = stage(io::Error::from_raw_os_error(ERROR_NOT_FOUND as i32));
            assert!(optional_logon_sid(Err(missing)).unwrap().is_none());
            let denied = stage(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
            let error = optional_logon_sid(Err(denied)).unwrap_err();
            assert!(win_error(&error, ERROR_ACCESS_DENIED));
        }
        assert!(buffer(3).logon_sid().is_err());
        assert!(buffer(4).logon_sid().unwrap().is_none());
        let mut groups = buffer(4);
        groups.words[0] = 1;
        assert!(groups.logon_sid().is_err());
        groups.words[0] = 2;
        assert!(groups.logon_sid().is_err());
        let mut null_sid = buffer(size_of::<TOKEN_GROUPS>());
        null_sid.words[0] = 1;
        assert!(null_sid.logon_sid().is_err());
    }

    #[test]
    fn token_buffer_validation_rejects_short_and_missing_sid() {
        let error = buffer(size_of::<TOKEN_USER>() - 1).user_sid().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "token user buffer is too small");

        let error = buffer(size_of::<TOKEN_USER>()).user_sid().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "token user has no SID");
        assert_eq!(
            super::super::current_user_sid().unwrap(),
            super::super::current_user_sid().unwrap()
        );
    }

    #[test]
    fn integrity_requires_a_complete_label_and_an_in_buffer_sid() {
        let header = size_of::<TOKEN_MANDATORY_LABEL>();
        assert!(buffer(header - 1).integrity_sid().is_err());
        assert!(buffer(header).integrity_sid().is_err());

        let mut label = buffer(header + size_of::<SID>());
        label.words[0] = label.words.as_ptr().addr() + header;
        // A complete zero-revision SID must still fail Windows validation.
        assert!(label.integrity_sid().is_err());

        let start = label.words.as_mut_ptr().cast::<u8>().wrapping_add(header);
        // SAFETY: Space for the complete aligned SID follows the label.
        let sid = unsafe { &mut *start.cast::<SID>() };
        sid.Revision = 1;
        sid.SubAuthorityCount = 1;
        sid.IdentifierAuthority.Value[5] = 16;
        sid.SubAuthority[0] = 8192;
        assert_eq!(label.integrity_sid().unwrap(), "S-1-16-8192");

        let mut short = label
            .finish((header + size_of::<SID>() - 1) as u32)
            .unwrap();
        assert!(short.integrity_sid().is_err());
        short.words[0] += size_of::<SID>();
        assert!(short.integrity_sid().is_err());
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
