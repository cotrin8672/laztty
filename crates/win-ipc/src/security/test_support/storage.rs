//! ACL fixtures for isolated temporary test directories.
use super::*;
use std::{
    fs::OpenOptions,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use windows_sys::Win32::{
    Foundation::ERROR_INVALID_OWNER,
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        OWNER_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        READ_CONTROL,
    },
};

/// Create one new directory with Administrators as owner and with access for
/// the current user, Administrators and SYSTEM. Never rewrite an existing one.
/// Only an invalid owner on a non-CI run permits skipping the fixture.
pub fn create_administrators_owned_directory(path: &Path) -> io::Result<bool> {
    let sid = current_user_sid()?;
    let acl = SecurityDescriptor::from_sddl(&format!(
        "O:BAD:(A;OICI;FA;;;{sid})(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)"
    ))?;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: wide is NUL-terminated and acl lives throughout the call.
    match checked(unsafe { CreateDirectoryW(wide.as_ptr(), &acl.attributes()) }) {
        Ok(()) => {
            assert_eq!(directory_owner_sid(path)?, "S-1-5-32-544");
            Ok(true)
        }
        Err(error)
            if win_error(&error, ERROR_INVALID_OWNER)
                && std::env::var_os("CI").is_none()
                && std::env::var_os("GITHUB_ACTIONS").is_none() =>
        {
            eprintln!("SKIP Administrators-owned ACL fixture: ERROR_INVALID_OWNER ({error})");
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Read the actual owner of a test directory, not the descriptor requested
/// when creating it.
pub fn directory_owner_sid(path: &Path) -> io::Result<String> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let (mut owner, mut descriptor) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: file owns a live handle and output pointers have dedicated storage.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: GetSecurityInfo returned one LocalFree allocation.
    let _descriptor = unsafe { LocalAllocation::from_raw(descriptor) };
    if owner.is_null() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "missing owner"));
    }
    // SAFETY: owner points into the live descriptor.
    sid_to_utf8(&unsafe { SidString::new(owner) }?)
}
