use anyhow::{Context, Result};
use data_encoding::HEXLOWER;
use laztty_win_ipc::{
    pipe::create_server,
    security::{SecurityDescriptor, create_private_directory},
};
use std::path::Path;
use tokio::net::windows::named_pipe::NamedPipeServer;

pub(super) fn credentials() -> Result<(String, String)> {
    let random = random_bytes::<48>()?;
    Ok((
        format!("{}{}", crate::PIPE_PREFIX, HEXLOWER.encode(&random[..16])),
        HEXLOWER.encode(&random[16..]),
    ))
}

pub(super) fn anchor_ticket() -> Result<String> {
    Ok(HEXLOWER.encode(&random_bytes::<16>()?))
}

pub(super) fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut random = [0u8; N];
    getrandom::fill(&mut random).context("fill random bytes from the system")?;
    Ok(random)
}

pub(super) struct UserOnly(SecurityDescriptor);

impl UserOnly {
    pub fn new() -> Result<Self> {
        Ok(Self(SecurityDescriptor::for_current_user("", "GA")?))
    }

    pub fn create_socket_directory(path: &Path) -> Result<()> {
        create_private_directory(path)?;
        Ok(())
    }

    pub fn listen(&self, path: &str, first: bool) -> Result<NamedPipeServer> {
        create_server(path, &self.0, first, Some(super::server::MAX_CLIENTS + 1))
            .context("create local surface pipe")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_win_ipc::security::checked;
    use std::{ffi::c_void, mem, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetFileSecurityW,
        GetSecurityDescriptorDacl,
    };

    unsafe fn descriptor_dacl(descriptor: *mut c_void) -> *mut ACL {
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

    unsafe fn assert_single_user_ace(actual: *mut ACL, intended: *mut ACL) {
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

    #[test]
    fn kernel_socket_file_and_directory_have_a_single_user_ace() {
        let socket = super::super::socket::Endpoint::bind(std::sync::Arc::new(|_| {})).unwrap();
        let env = socket.child_env();
        let path = Path::new(&env[0].1);
        let acl = UserOnly::new().unwrap();

        for path in [path, path.parent().unwrap()] {
            let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut size = 0;
            // SAFETY: `path` is null-terminated UTF-16; first call queries required buffer size.
            unsafe {
                GetFileSecurityW(
                    path.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    0,
                    &mut size,
                );
                assert!(size > 0);
                let mut buffer = vec![0usize; (size as usize).div_ceil(mem::size_of::<usize>())];
                let descriptor = buffer.as_mut_ptr().cast();
                checked(GetFileSecurityW(
                    path.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    descriptor,
                    size,
                    &mut size,
                ))
                .unwrap();
                assert_single_user_ace(
                    descriptor_dacl(descriptor),
                    descriptor_dacl(acl.0.attributes().lpSecurityDescriptor),
                );
            }
        }
    }
}
