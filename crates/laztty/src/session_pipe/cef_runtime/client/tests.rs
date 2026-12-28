use super::*;
use std::fs;

fn fixture(root: &Path) -> Result<Inventory> {
    fs::create_dir_all(root.join("locales"))?;
    let mut expected = Inventory::new();
    for name in [HOST, DLL, "libcef.dll", "locales/ja_NEUTER.pak"] {
        fs::write(root.join(name), name)?;
        expected.insert(name.into(), sha256(name.as_bytes())?);
    }
    inventory(&serde_json::to_string(&expected)?)
}

#[test]
fn refuse_noncanonical_names_and_duplicate_inventory_entries() {
    for invalid in [
        "../evil.dll",
        "locales/../host.pak",
        "locales/:stream.pak",
        "locales\\en.pak",
    ] {
        assert!(!known(invalid));
    }
    assert!(
        inventory(r#"{"laztty-cef.dll":"","laztty-cef.exe":"","libcef.dll":"","libcef.dll":""}"#)
            .is_err()
    );
}

#[test]
fn a_verified_helper_cannot_be_replaced_and_extra_dll_fails_closed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("cef");
    let expected = fixture(&root)?;
    let held = Verified::open(root.clone(), expected.clone())?;
    assert!(fs::write(root.join(DLL), "changed").is_err());
    fs::write(root.join("extra.dll"), "untrusted")?;
    assert!(held.check_members().is_err());
    drop(held);
    fs::remove_file(root.join("extra.dll"))?;
    fs::write(root.join("libcef.dll"), "changed")?;
    assert!(Verified::open(root.clone(), expected.clone()).is_err());
    fs::write(root.join("libcef.dll"), "libcef.dll")?;
    fs::write(root.join(DLL), "changed")?;
    assert!(Verified::open(root.clone(), expected.clone()).is_err());
    fs::remove_file(root.join(DLL))?;
    assert!(Verified::open(root, expected).is_err());
    Ok(())
}

#[cfg(feature = "server")]
#[test]
fn staged_copy_survives_source_removal_and_rejects_unknown_files_on_retirement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("installed");
    let target = tmp.path().join("retained");
    let expected = fixture(&source)?;
    copy_files(source.clone(), &target, expected.clone())?;
    copy_files(source.clone(), &target, expected.clone())?;
    fs::remove_dir_all(source)?;
    drop(Verified::open(target.clone(), expected)?);
    let extra = target.join("locales/extra.pak");
    fs::write(&extra, "extra")?;
    assert!(super::super::retire(&target).is_err());
    assert!(target.join(HOST).is_file());
    fs::remove_file(extra)?;
    super::super::retire(&target)?;
    assert!(!target.exists());
    Ok(())
}

#[test]
fn only_private_prefixes_in_an_unpublished_generation_are_recoverable() -> Result<()> {
    use laztty_win_ipc::package::MANIFEST;
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("installed");
    let target = tmp.path().join("retained");
    let expected = fixture(&source)?;
    let stage = || copy_files(source.clone(), &target, expected.clone());
    stage()?;
    let helper = target.join(HOST);
    let locale = target.join("locales/ja_NEUTER.pak");
    fs::write(&helper, "laz")?;
    fs::write(&locale, "")?;
    let published = tmp.path().join(MANIFEST);
    fs::write(&published, "published")?;
    assert!(stage().is_err());
    assert_eq!(fs::read(&helper)?, b"laz");
    fs::remove_file(published)?;
    stage()?;
    assert_eq!(fs::read(&helper)?, HOST.as_bytes());
    assert_eq!(fs::read(&locale)?, b"locales/ja_NEUTER.pak");
    fs::write(&helper, "bad")?;
    assert!(stage().is_err());
    assert_eq!(fs::read(&helper)?, b"bad");
    fs::write(&helper, "laz")?;
    fs::hard_link(&helper, tmp.path().join("alias"))?;
    assert!(stage().is_err());
    assert_eq!(fs::read(helper)?, b"laz");
    Ok(())
}
