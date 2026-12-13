//! Check the object behind the open handle before trusting workspace data.
use super::{LocalAllocation, SidString, checked, create_private_directory, current_user_sid};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce, INHERIT_ONLY_ACE, INHERITED_ACE,
        OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ALL_ACCESS, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
        READ_CONTROL,
    },
    System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    SharedParent,
    PrivateDirectory,
    PrivateFile,
}

/// Check an existing shared application directory without changing its ACL.
pub fn verify_user_directory(path: &Path) -> io::Result<()> {
    verify_directory(path, Kind::SharedParent)
}

/// Create or validate one component under an already trusted parent.
pub fn ensure_private_directory(path: &Path) -> io::Result<()> {
    if let Err(error) = create_private_directory(path)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    verify_directory(path, Kind::PrivateDirectory)
}

fn verify_directory(path: &Path, kind: Kind) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    verify(&file, kind)
}

/// Open with FILE_FLAG_OPEN_REPARSE_POINT and verify before reading or truncating.
/// Continue using the same handle after verification.
pub fn verify_private_file(file: &File) -> io::Result<()> {
    verify(file, Kind::PrivateFile)
}

fn denied(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

fn verify(file: &File, kind: Kind) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the handle and info is a writable output structure.
    checked(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied("workspace storage cannot be a reparse point"));
    }
    let directory = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    if directory != (kind != Kind::PrivateFile) {
        return Err(denied("unexpected workspace storage object type"));
    }
    if !directory && info.nNumberOfLinks != 1 {
        return Err(denied("workspace file must have exactly one link"));
    }
    verify_access(file, kind, &current_user_sid()?)
}

fn verify_access(file: &File, kind: Kind, user: &str) -> io::Result<()> {
    let (mut owner, mut dacl, mut descriptor) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: file remains open and each requested output has dedicated storage.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: GetSecurityInfo returned one LocalFree allocation containing owner and DACL.
    let _descriptor = unsafe { LocalAllocation::from_raw(descriptor) };
    if owner.is_null() || dacl.is_null() {
        return Err(denied("workspace storage requires an owner and DACL"));
    }
    // SAFETY: owner points into the live descriptor.
    let owner = unsafe { SidString::new(owner) }?
        .to_utf8()
        .map_err(io::Error::other)?;
    if owner != user {
        return Err(denied("workspace storage belongs to another user"));
    }
    // SAFETY: dacl is non-null and backed by the descriptor for the entire loop.
    let count = unsafe { (*dacl).AceCount };
    if kind != Kind::SharedParent && count != 1 {
        return Err(denied("private storage requires a single user ACE"));
    }
    for index in 0..count {
        let mut raw = ptr::null_mut();
        // SAFETY: index is below AceCount, and raw receives an ACE within dacl.
        checked(unsafe { GetAce(dacl, index.into(), &mut raw) })?;
        // SAFETY: Each returned ACE begins with an ACE_HEADER.
        let header = unsafe { *raw.cast::<ACE_HEADER>() };
        let ty = u32::from(header.AceType);
        let flags = u32::from(header.AceFlags);
        if kind == Kind::SharedParent
            && (ty == ACCESS_DENIED_ACE_TYPE || flags & INHERIT_ONLY_ACE != 0)
        {
            continue;
        }
        if ty != ACCESS_ALLOWED_ACE_TYPE {
            return Err(denied("unsupported workspace access control entry"));
        }
        let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: GetSecurityInfo returned a Windows allow ACE. Its variable-length
        // SID begins at SidStart and is owned by the still-live descriptor.
        let (mask, sid) = unsafe {
            (
                (*ace).Mask,
                SidString::new((&raw mut (*ace).SidStart).cast())?,
            )
        };
        let sid = sid.to_utf8().map_err(io::Error::other)?;
        if kind == Kind::SharedParent {
            // Local System and the built-in Administrators group may also manage the parent.
            if sid != user
                && !matches!(sid.as_str(), "S-1-5-18" | "S-1-5-32-544")
                && mask & !(FILE_GENERIC_READ | FILE_GENERIC_EXECUTE) != 0
            {
                return Err(denied("another principal can modify the workspace parent"));
            }
        } else {
            let inherit = if kind == Kind::PrivateDirectory {
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
            } else {
                0
            };
            if sid != user || mask != FILE_ALL_ACCESS || flags & !INHERITED_ACE != inherit {
                return Err(denied("workspace storage lacks a private user-only ACL"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
