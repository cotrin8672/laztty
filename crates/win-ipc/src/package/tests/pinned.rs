use super::*;
use crate::security::{create_private_directory, create_private_file};
use std::{fs, io::Write, path::Path, sync::Arc};

fn populate(dir: &Path, private: bool) -> Result<()> {
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        if private {
            create_private_file(&path)?.write_all(bytes)
        } else {
            fs::write(path, bytes)
        }
    };
    let json = fixture();
    write(MANIFEST, json.as_bytes())?;
    write(SIGNATURE, &HEXLOWER.decode(OPENSSL_SIGNATURE.as_bytes())?)?;
    for (name, _) in signed(&json)?.files() {
        write(name, name.as_bytes())?;
    }
    Ok(())
}

#[test]
fn retain_every_file_until_the_runtime_is_dropped() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    populate(dir, false)?;
    let client = dir.join(Role::Client.filename());
    let package = PinnedRuntime::installed(&client, Role::Client, &[PIN])?;
    assert_eq!(package.manifest().generation(), GENERATION);
    let server = package.path(Role::Server);
    assert_eq!(server, dir.canonicalize()?.join(Role::Server.filename()));
    package.require_local_image(&server, Role::Server)?;
    let _peer = package.pin_peer(&server, Role::Server)?;
    assert!(package.pin_peer(&client, Role::Server).is_err());
    assert!(PinnedRuntime::installed(&client, Role::Server, &[PIN]).is_err());
    assert!(PinnedRuntime::installed(Path::new("laztty.exe"), Role::Client, &[PIN]).is_err());
    assert!(PinnedRuntime::installed(&server, Role::Server, &[]).is_err());
    let names = package.manifest().files().map(|(name, _)| name);
    for name in names.into_iter().chain([MANIFEST, SIGNATURE]) {
        let file = dir.join(name);
        assert!(fs::write(&file, []).is_err(), "{name}");
        assert!(
            fs::rename(&file, dir.join("replacement")).is_err(),
            "{name}"
        );
    }
    drop(package);
    fs::write(&client, "wrong client")?;
    assert!(PinnedRuntime::installed(&server, Role::Server, &[PIN]).is_err());
    Ok(())
}

#[test]
fn a_peer_copy_requires_the_right_role_and_signed_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    populate(tmp.path(), false)?;
    let server = tmp.path().join(Role::Server.filename());
    let runtime = PinnedRuntime::installed(&server, Role::Server, &[PIN])?;
    let peer = tempfile::tempdir()?;
    let client = peer.path().join(Role::Client.filename());
    fs::copy(&server, &client)?;
    assert!(runtime.pin_peer(&client, Role::Client).is_err());
    fs::copy(runtime.path(Role::Client), &client)?;
    assert!(runtime.require_local_image(&client, Role::Client).is_err());
    let held = runtime.pin_peer(&client, Role::Client)?;
    assert!(Arc::ptr_eq(
        &held,
        &runtime.pin_peer(&client, Role::Client)?
    ));
    let second = tempfile::tempdir()?;
    let other_client = second.path().join(Role::Client.filename());
    fs::copy(runtime.path(Role::Client), &other_client)?;
    let other = runtime.pin_peer(&other_client, Role::Client)?;
    assert!(!Arc::ptr_eq(&held, &other));
    assert!(fs::write(&client, "changed").is_err());
    drop(held);
    fs::write(&client, "changed")?;
    assert!(runtime.pin_peer(&client, Role::Client).is_err());
    assert!(fs::write(&other_client, "changed").is_err());
    drop(other);
    fs::write(&other_client, "changed")?;
    assert!(runtime.pin_peer(&other_client, Role::Client).is_err());
    Ok(())
}

#[test]
fn a_staged_runtime_requires_private_files_and_the_selected_generation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join(GENERATION);
    create_private_directory(&dir)?;
    populate(&dir, true)?;
    let staged = || PinnedRuntime::staged(&dir, GENERATION, &[PIN]);
    staged()?.verify_private_files()?;
    assert!(PinnedRuntime::staged(&dir, &"0".repeat(64), &[PIN]).is_err());
    assert!(PinnedRuntime::staged(Path::new(GENERATION), GENERATION, &[PIN]).is_err());
    let server = dir.join(Role::Server.filename());
    let alias = tmp.path().join("alias");
    fs::hard_link(&server, &alias)?;
    assert!(staged().is_err());
    fs::remove_file(alias)?;
    drop(staged()?);
    let signature = dir.join(SIGNATURE);
    fs::write(&signature, [0; 65])?;
    assert!(staged().is_err());
    fs::remove_file(signature)?;
    assert!(staged().is_err());
    Ok(())
}

#[test]
fn an_invalid_or_incomplete_package_cannot_downgrade() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    populate(tmp.path(), false)?;
    let client = tmp.path().join(Role::Client.filename());
    let installed = || PinnedRuntime::installed(&client, Role::Client, &[PIN]);
    let dll = tmp.path().join("conpty.dll");
    fs::write(&dll, b"other")?;
    assert!(installed().is_err());
    fs::remove_file(&dll)?;
    assert!(installed().is_err());
    fs::write(&dll, b"conpty.dll")?;
    drop(installed()?);
    fs::write(tmp.path().join(MANIFEST), [0; 4097])?;
    assert!(installed().is_err());
    fs::write(tmp.path().join(MANIFEST), b"{}")?;
    assert!(installed().is_err());
    Ok(())
}

#[test]
fn installed_scoop_junction_is_resolved_once_but_a_staged_junction_is_rejected() -> Result<()> {
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("v1");
    create_private_directory(&dir)?;
    populate(&dir, true)?;
    let junction = tmp.path().join("current");
    let link = |version: &str| -> Result<()> {
        let result = Command::new("cmd.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .current_dir(tmp.path())
            .args(["/d", "/c", "mklink", "/J", "current", version])
            .output()?;
        ensure!(
            result.status.success(),
            "creating test junction: {result:?}"
        );
        Ok(())
    };
    link("v1")?;
    assert!(PinnedRuntime::staged(&junction, GENERATION, &[PIN]).is_err());
    let path = junction.join(Role::Client.filename());
    let installed = PinnedRuntime::installed(&path, Role::Client, &[PIN])?;
    fs::create_dir(tmp.path().join("v2"))?;
    fs::remove_dir(&junction)?;
    link("v2")?;
    assert!(PinnedRuntime::installed(&path, Role::Client, &[PIN]).is_err());
    assert_eq!(
        installed.path(Role::Server),
        dir.canonicalize()?.join(Role::Server.filename())
    );
    assert_eq!(
        fs::read(installed.path(Role::Server))?,
        b"laztty-server.exe"
    );
    Ok(())
}

#[test]
fn suspended_child_image_is_queryable_before_its_first_instruction() -> Result<()> {
    use std::{
        os::windows::{io::AsHandle, process::CommandExt},
        process::Command,
    };
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    populate(dir, false)?;
    // A real PE in a private test directory. Never resume or execute the copied test runner.
    let server = dir.join(Role::Server.filename());
    fs::copy(std::env::current_exe()?, &server)?;
    let digest = sha256(fs::File::open(&server)?)?;
    let json = fixture().replace(signed(&fixture())?.image(Role::Server), &digest);
    let signature = SigningKey::from_bytes(&[77; 32]).sign(json.as_bytes());
    fs::write(dir.join(MANIFEST), json)?;
    fs::write(dir.join(SIGNATURE), signature.to_bytes())?;
    let package =
        PinnedRuntime::installed(&dir.join(Role::Client.filename()), Role::Client, &[PIN])?;
    let mut child = Command::new(package.path(Role::Server))
        .arg("--list")
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .spawn()?;
    // Reap even on a failed query before reporting any mismatch.
    let path = child
        .as_handle()
        .try_clone_to_owned()
        .and_then(|handle| crate::process::image_path(&handle));
    child.kill()?;
    child.wait()?;
    let path = std::path::PathBuf::from(path?);
    package.require_local_image(&path, Role::Server)?;
    assert!(package.require_local_image(&path, Role::Client).is_err());
    Ok(())
}
