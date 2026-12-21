use super::*;
use std::{
    fs,
    os::windows::{fs::symlink_file, process::CommandExt},
    process::Command,
};
use windows_sys::Win32::{
    Foundation::ERROR_PRIVILEGE_NOT_HELD,
    Security::{
        Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW},
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::Threading::CREATE_NO_WINDOW,
};

fn directory_with_acl(path: &Path, extra: &str) {
    let sid = current_user_sid().unwrap();
    let acl =
        SecurityDescriptor::from_sddl(&format!("O:{sid}D:P(A;OICI;FA;;;{sid}){extra}")).unwrap();
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide is terminated, and acl outlives the CreateDirectoryW call.
    checked(unsafe { CreateDirectoryW(wide.as_ptr(), &acl.attributes()) }).unwrap();
}

fn directory_with_unprotected_acl(path: &Path) {
    let sid = current_user_sid().unwrap();
    let acl = SecurityDescriptor::from_sddl(&format!("O:{sid}D:(A;OICI;FA;;;{sid})")).unwrap();
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide is terminated, and acl outlives the CreateDirectoryW call.
    checked(unsafe { CreateDirectoryW(wide.as_ptr(), &acl.attributes()) }).unwrap();
    let (mut present, mut defaulted, mut dacl) = (0, 0, ptr::null_mut());
    // SAFETY: acl is a valid self-relative security descriptor.
    checked(unsafe {
        GetSecurityDescriptorDacl(
            acl.attributes().lpSecurityDescriptor,
            &mut present,
            &mut dacl,
            &mut defaulted,
        )
    })
    .unwrap();
    assert_ne!(present, 0);
    // Windows protects an explicitly supplied DACL on create; clear the bit to
    // exercise an unprotected DACL with the same single-user ACE.
    // SAFETY: wide is terminated and dacl points into the live acl descriptor.
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null_mut(),
        )
    };
    assert_eq!(status, 0);
}

fn rejected(result: io::Result<()>) {
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn creates_one_level_and_checks_inherited_files_and_link_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private");
    assert!(ensure_private_directory(&dir.join("nested")).is_err());
    assert!(!dir.exists());
    ensure_private_directory(&dir).unwrap();
    ensure_private_directory(&dir).unwrap();
    verify_user_directory(&dir).unwrap();
    let parent = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&dir)
        .unwrap();
    rejected(verify_access(&parent, Kind::SharedParent, "S-1-5-32-544"));
    let path = dir.join("state");
    let file = create_private_file(&path).unwrap();
    assert_eq!(
        create_private_file(&path).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let lock = dir.join("lease");
    drop(open_private_lock(&lock).unwrap());
    verify_private_file(&open_private_lock(&lock).unwrap()).unwrap();
    verify_private_file(&file).unwrap();
    // Substitute a different caller without requiring privileges to change the owner.
    let mismatch = verify_access(&file, Kind::PrivateFile, "S-1-0-0").unwrap_err();
    assert_eq!(
        mismatch.to_string(),
        "workspace storage belongs to another user"
    );
    rejected(ensure_private_directory(&path));
    fs::hard_link(&path, dir.join("alias")).unwrap();
    rejected(verify_private_file(&file));
}

#[test]
fn unprotected_private_directory_dacl_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("unprotected");
    directory_with_unprotected_acl(&dir);
    rejected(verify_private_directory(&dir));
    rejected(ensure_private_directory(&dir));
}

#[test]
fn shared_parent_may_grant_read_only_access_but_private_storage_cannot() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shared");
    directory_with_acl(&dir, "(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;WD)");
    verify_user_directory(&dir).unwrap();
    rejected(ensure_private_directory(&dir));
    // Failure must not silently rewrite the shared directory's existing ACL.
    rejected(ensure_private_directory(&dir));
    let file = File::create_new(dir.join("state")).unwrap();
    rejected(verify_private_file(&file));
    drop(file);
    rejected(open_private_lock(&dir.join("state")).map(drop));
    // A private parent can mask an omitted file descriptor on a standard
    // desktop. These files must not inherit even a read-only grant.
    verify_private_file(&create_private_file(&dir.join("explicit")).unwrap()).unwrap();
    verify_private_file(&open_private_lock(&dir.join("explicit.lock")).unwrap()).unwrap();
    ensure_private_directory(&dir.join("private")).unwrap();
}

#[test]
fn shared_parent_ignores_denies_and_inherit_only_grants_but_checks_later_entries() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, ace) in [("deny", "(D;;FW;;;AN)"), ("children", "(A;OICIIO;FW;;;WD)")] {
        let parent = tmp.path().join(name);
        directory_with_acl(&parent, ace);
        verify_user_directory(&parent).unwrap();
        rejected(ensure_private_directory(&parent));
        ensure_private_directory(&parent.join("private")).unwrap();

        let writable = tmp.path().join(format!("{name}-writable"));
        directory_with_acl(&writable, &format!("{ace}(A;;FW;;;WD)"));
        rejected(verify_user_directory(&writable));
    }
}

#[test]
fn shared_parent_rejects_untrusted_writers_and_delete_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, rights) in [("write", "FW"), ("delete", "SD"), ("acl", "WD")] {
        let dir = tmp.path().join(name);
        directory_with_acl(&dir, &format!("(A;;{rights};;;WD)"));
        rejected(verify_user_directory(&dir));
    }
}

#[test]
fn reparse_points_are_rejected_even_when_the_target_is_private() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("target");
    ensure_private_directory(&target).unwrap();
    let result = Command::new("cmd.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(tmp.path())
        .args(["/d", "/c", "mklink", "/J", "junction", "target"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let junction = tmp.path().join("junction");
    rejected(verify_user_directory(&junction));
    rejected(ensure_private_directory(&junction));
    ensure_private_directory(&target).unwrap();

    let state = target.join("state");
    verify_private_file(&create_private_file(&state).unwrap()).unwrap();
    let link = target.join("link");
    let path = match symlink_file(&state, &link) {
        Ok(()) => &link,
        // Without Developer Mode or symlink privileges, exercise the same
        // handle check with a junction and distinguish it from a type error.
        Err(error) if crate::security::win_error(&error, ERROR_PRIVILEGE_NOT_HELD) => &junction,
        Err(error) => panic!("create file symlink: {error}"),
    };
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap();
    let error = verify_private_file(&file).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(
        error.to_string(),
        "workspace storage cannot be a reparse point"
    );
}

#[test]
fn malformed_ace_headers_are_rejected_before_reading_the_rest() {
    fn checked(kind: Kind, ace_type: u8, flags: u8, size: u16) -> io::Result<Option<u32>> {
        let mut header = ACE_HEADER {
            AceType: ace_type,
            AceFlags: flags,
            AceSize: size,
        };
        checked_ace(kind, (&mut header as *mut ACE_HEADER).cast())
    }

    assert_eq!(
        checked(
            Kind::PrivateDirectory,
            ACCESS_ALLOWED_ACE_TYPE as u8,
            0,
            size_of::<ACCESS_ALLOWED_ACE>() as u16,
        )
        .unwrap(),
        Some(0)
    );
    assert_eq!(
        checked(
            Kind::PrivateDirectory,
            ACCESS_ALLOWED_ACE_TYPE as u8,
            0,
            size_of::<ACE_HEADER>() as u16,
        )
        .unwrap_err()
        .to_string(),
        "truncated workspace access control entry"
    );
    assert_eq!(
        checked(
            Kind::PrivateDirectory,
            ACCESS_DENIED_ACE_TYPE as u8,
            0,
            size_of::<ACCESS_ALLOWED_ACE>() as u16,
        )
        .unwrap_err()
        .to_string(),
        "unsupported workspace access control entry"
    );
    assert_eq!(
        checked(
            Kind::SharedParent,
            ACCESS_ALLOWED_ACE_TYPE as u8,
            INHERIT_ONLY_ACE as u8,
            size_of::<ACCESS_ALLOWED_ACE>() as u16,
        )
        .unwrap(),
        None
    );
}

#[test]
fn private_storage_rejects_inherited_aces() {
    let sid = current_user_sid().unwrap();
    let error = verify_grant(
        Kind::PrivateDirectory,
        &sid,
        &sid,
        FILE_ALL_ACCESS,
        OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE | INHERITED_ACE,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "private storage ACE cannot be inherited");
}

#[test]
fn embedded_nul_does_not_create_a_truncated_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let err = create_private_directory(&tmp.path().join("before\0after")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(!tmp.path().join("before").exists());
}

#[test]
fn administrators_owned_shared_parent_is_accepted_without_rewriting_owner() {
    use crate::security::test_support::{
        create_administrators_owned_directory, directory_owner_sid,
    };

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shared");
    if !create_administrators_owned_directory(&dir).unwrap() {
        return;
    }
    verify_user_directory(&dir).unwrap();
    rejected(verify_private_directory(&dir));
    assert_eq!(directory_owner_sid(&dir).unwrap(), "S-1-5-32-544");
    eprintln!("Administrators-owned shared parent: actual owner verified and ACL accepted");
}

#[test]
fn shared_parent_rejects_users_write_access_even_with_current_user_owner() {
    use crate::security::test_support::directory_owner_sid;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shared");
    directory_with_acl(&dir, "(A;OICI;FW;;;BU)");
    assert_eq!(
        directory_owner_sid(&dir).unwrap(),
        current_user_sid().unwrap()
    );
    rejected(verify_user_directory(&dir));
}

#[test]
fn shared_grants_distinguish_trusted_writers_and_untrusted_readers() {
    let user = "S-1-5-21-100-200-300-1000";
    let cases = [
        (user, true),
        ("S-1-5-18", true),
        ("S-1-5-32-544", true),
        ("S-1-5-21-100-200-300-1001", false),
        ("S-1-1-0", false),
        ("S-1-5-32-545", false),
    ];
    for (sid, trusted_writer) in cases {
        for mask in [
            FILE_GENERIC_READ,
            FILE_GENERIC_EXECUTE,
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
        ] {
            verify_grant(Kind::SharedParent, user, sid, mask, 0).unwrap();
        }
        for mask in [
            FILE_ALL_ACCESS,
            GENERIC_WRITE,
            FILE_GENERIC_READ | GENERIC_WRITE,
        ] {
            assert_eq!(
                verify_grant(Kind::SharedParent, user, sid, mask, 0).is_ok(),
                trusted_writer,
                "{sid}: {mask:x}"
            );
        }
        for (kind, flags) in [
            (
                Kind::PrivateDirectory,
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
            ),
            (Kind::PrivateFile, 0),
        ] {
            assert_eq!(
                verify_grant(kind, user, sid, FILE_ALL_ACCESS, flags).is_ok(),
                sid == user,
                "{kind:?}: {sid}"
            );
        }
    }
}

#[test]
fn private_grants_reject_wrong_masks_and_flags_independently() {
    let user = "S-1-5-21-100-200-300-1000";
    for (kind, flags) in [
        (
            Kind::PrivateDirectory,
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
        ),
        (Kind::PrivateFile, 0),
    ] {
        verify_grant(kind, user, user, FILE_ALL_ACCESS, flags).unwrap();
        for bit in 0..u32::BITS {
            // One wrong access bit is enough, even under the right SID and flags.
            rejected(verify_grant(
                kind,
                user,
                user,
                FILE_ALL_ACCESS ^ (1 << bit),
                flags,
            ));
            let changed = flags ^ (1 << bit);
            // Files can inherit their user ACE; directories require an explicit one.
            assert_eq!(
                verify_grant(kind, user, user, FILE_ALL_ACCESS, changed).is_ok(),
                kind == Kind::PrivateFile && changed == INHERITED_ACE,
                "{kind:?}: {changed:x}"
            );
        }
    }
}
