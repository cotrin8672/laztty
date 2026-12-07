use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    io, mem,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::*, Cryptography::*, GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub(super) fn credentials() -> Result<(String, String)> {
    let random = random_bytes::<48>()?;
    Ok((
        format!("{}{}", crate::PIPE_PREFIX, hex(&random[..16])),
        hex(&random[16..]),
    ))
}

pub(super) fn anchor_ticket() -> Result<String> {
    Ok(hex(&random_bytes::<16>()?))
}

pub(super) fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut random = [0u8; N];
    let status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            random.as_mut_ptr(),
            random.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    ensure!(status >= 0, "system random generator failed ({status:#x})");
    Ok(random)
}

pub(super) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| {
            [
                char::from(DIGITS[(b >> 4) as usize]),
                char::from(DIGITS[(b & 15) as usize]),
            ]
        })
        .collect()
}

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) struct UserOnly(Local);
impl UserOnly {
    pub fn new() -> Result<Self> {
        Self::with_access("", "GA")
    }

    fn with_access(flags: &str, access: &str) -> Result<Self> {
        // A protected DACL granting access to the actual token user works for
        // elevated terminals too, where the default object owner may be a group.
        unsafe {
            let mut handle = ptr::null_mut();
            checked(OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY,
                &mut handle,
            ))?;
            let token = OwnedHandle::from_raw_handle(handle);
            let mut size = 0;
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                ptr::null_mut(),
                0,
                &mut size,
            );
            ensure!(size > 0, "cannot get token user length");
            let mut user = vec![0usize; (size as usize).div_ceil(mem::size_of::<usize>())];
            checked(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                user.as_mut_ptr().cast(),
                size,
                &mut size,
            ))?;
            let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let mut sid_string = ptr::null_mut();
            checked(ConvertSidToStringSidW(sid, &mut sid_string))?;
            let _sid_allocation = Local(sid_string.cast());
            let mut len = 0;
            while *sid_string.add(len) != 0 {
                len += 1;
            }
            let sid = String::from_utf16(std::slice::from_raw_parts(sid_string, len))?;
            let sddl: Vec<u16> = format!("D:P(A;{flags};{access};;;{sid})\0")
                .encode_utf16()
                .collect();
            let mut descriptor = ptr::null_mut();
            checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            ))?;
            Ok(Self(Local(descriptor)))
        }
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }

    pub fn create_socket_directory(path: &Path) -> Result<()> {
        // The socket file inherits the user-only ACE when Winsock binds it.
        let acl = Self::with_access("OICI", "FA")?;
        let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // The path and descriptor remain alive through CreateDirectoryW.
        checked(unsafe { CreateDirectoryW(path.as_ptr(), &acl.attributes()) })?;
        Ok(())
    }

    pub fn listen(&self, path: &str, first: bool) -> Result<NamedPipeServer> {
        let mut security = self.attributes();
        // Both structures remain alive through CreateNamedPipeW.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .max_instances(super::server::MAX_CLIENTS + 1)
                .create_with_security_attributes_raw(
                    path,
                    (&mut security as *mut SECURITY_ATTRIBUTES).cast(),
                )
        }
        .context("create local surface pipe")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetFileSecurityW,
        GetSecurityDescriptorControl, GetSecurityDescriptorDacl, SE_DACL_PROTECTED,
    };

    unsafe fn descriptor_dacl(descriptor: *mut c_void) -> *mut ACL {
        let (mut present, mut defaulted, mut dacl) = (0, 0, ptr::null_mut());
        checked(unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        })
        .unwrap();
        assert_ne!(present, 0);
        assert!(!dacl.is_null());
        dacl
    }

    unsafe fn assert_single_user_ace(actual: *mut ACL, intended: *mut ACL) {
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
    fn kernel_pipe_has_the_protected_single_user_dacl() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let acl = UserOnly::new().unwrap();
        let pipe = acl.listen(&credentials().unwrap().0, true).unwrap();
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
                    &mut descriptor
                ),
                0
            );
            let _descriptor = Local(descriptor);
            let (mut control, mut revision) = (0, 0);
            checked(GetSecurityDescriptorControl(
                descriptor,
                &mut control,
                &mut revision,
            ))
            .unwrap();
            assert_ne!(control & SE_DACL_PROTECTED, 0);
            assert_single_user_ace(actual, descriptor_dacl(acl.0.0));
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
                assert_single_user_ace(descriptor_dacl(descriptor), descriptor_dacl(acl.0.0));
            }
        }
    }
}
