use super::*;
use crate::session_wire as wire;
use std::io::Seek;

pub(super) fn fixture() -> (tempfile::TempDir, Registry) {
    let temp = tempfile::tempdir().unwrap();
    let mut hashes = Digests::new();
    for name in FILES {
        fs::write(temp.path().join(name), name).unwrap();
        hashes.insert(name.into(), sha256(name.as_bytes()).unwrap());
    }
    fs::write(
        temp.path().join(MANIFEST),
        serde_json::to_vec(&hashes).unwrap(),
    )
    .unwrap();
    let registry = Registry::lock(
        temp.path().join("runtimes"),
        temp.path().into(),
        hashes[FILES[0]].clone(),
        "a".repeat(64),
    )
    .unwrap();
    (temp, registry)
}

#[test]
fn administrators_owned_parent_accepts_a_private_runtime_registry() -> Result<()> {
    use laztty_win_ipc::security::test_support::{
        create_administrators_owned_directory, directory_owner_sid,
    };
    let temp = tempfile::tempdir()?;
    let parent = temp.path().join("laztty");
    if !create_administrators_owned_directory(&parent)? {
        return Ok(());
    }
    let root = crate::app_dir::under(temp.path())?.join("runtimes");
    let registry = Registry::lock(root, temp.path().into(), "build".into(), "login".into())?;
    verify_private_directory(&registry.root)?;
    assert_eq!(directory_owner_sid(&parent)?, "S-1-5-32-544");
    assert_eq!(
        directory_owner_sid(&registry.root)?,
        laztty_win_ipc::security::current_user_sid()?
    );
    Ok(())
}

#[test]
fn runtime_manifest_rejects_extra_or_legacy_entries() {
    let (temp, registry) = fixture();
    let mut files = hashes(
        &fs::read(temp.path().join(MANIFEST)).unwrap(),
        &registry.build,
    )
    .unwrap();
    files.insert(LEGACY_VIEW.into(), "a".repeat(64));
    assert!(hashes(&serde_json::to_vec(&files).unwrap(), &registry.build).is_err());
    files.remove(LEGACY_VIEW);
    files.insert("unknown.exe".into(), "b".repeat(64));
    assert!(hashes(&serde_json::to_vec(&files).unwrap(), &registry.build).is_err());
}

#[test]
fn package_is_pinned_and_mixed_versions_fail_closed() {
    let (temp, registry) = fixture();
    let image = VerifiedImage::open(&temp.path().join(FILES[0]))
        .unwrap()
        .unwrap();
    let dir = registry.stage(Some(&image)).unwrap();
    assert_eq!(registry.stage(Some(&image)).unwrap(), dir);
    let runtime = dir.join("conpty.dll");
    fs::write(temp.path().join("conpty.dll"), "update").unwrap();
    assert_eq!(fs::read_to_string(&runtime).unwrap(), "conpty.dll");
    fs::remove_file(&runtime).unwrap();
    assert!(registry.stage(Some(&image)).is_err());
    assert!(!runtime.exists());
    atomic_write(&runtime, b"mixed").unwrap();
    assert!(registry.stage(Some(&image)).is_err());
    assert_eq!(fs::read(&runtime).unwrap(), b"mixed");
    assert!(!valid_hash(&"../".repeat(24)));
    assert!(hashes(b"{}", &registry.build).is_err());
}

pub(super) fn registration(registry: &Registry) -> Registration {
    Registration {
        wire: wire::VERSION,
        owner: Owner::current(&registry.build, "instance", "endpoint").unwrap(),
    }
}

#[test]
fn staged_server_rechecks_files_before_publishing_registration() {
    let (_temp, launcher) = fixture();
    let dir = launcher.stage(None).unwrap();
    let _lease = pin(&dir).unwrap();
    let entry = registration(&launcher);
    let root = launcher.root.clone();
    let login = launcher.login.clone();
    drop(launcher);

    atomic_write(&dir.join("conpty.dll"), b"CONPTY.dll").unwrap();
    let server = Registry::lock(root, dir.clone(), entry.owner.build.clone(), login).unwrap();
    let image = VerifiedImage::open(&dir.join(FILES[0])).unwrap().unwrap();
    let error = server.register(&entry, Some(&image)).unwrap_err();
    assert!(
        error.to_string().contains("runtime hash mismatch"),
        "{error:#}"
    );
    assert!(!server.instance_file(&dir).exists());

    atomic_write(&dir.join("conpty.dll"), b"conpty.dll").unwrap();
    let _lease = server.register(&entry, Some(&image)).unwrap();
    assert!(server.instance_file(&dir).exists());
}

#[test]
fn executable_digest_is_reused_only_for_the_held_local_file() {
    let (temp, registry) = fixture();
    let dir = registry.stage(None).unwrap();
    let path = dir.join(FILES[0]);
    let image = VerifiedImage::open(&path).unwrap().unwrap();
    let mut file = checked_file(&path, &registry.build, Some(&image)).unwrap();
    // Matching handles do not read the full executable again.
    assert_eq!(file.stream_position().unwrap(), 0);
    drop(file);
    assert!(checked_file(&path, &"0".repeat(64), Some(&image)).is_err());
    assert!(File::options().write(true).open(&path).is_err());

    // A verified source is not a verification of an independent copy.
    let source = VerifiedImage::open(&temp.path().join(FILES[0]))
        .unwrap()
        .unwrap();
    let mut file = checked_file(&path, &registry.build, Some(&source)).unwrap();
    assert_eq!(file.stream_position().unwrap(), FILES[0].len() as u64);
    drop(file);
    drop(image);
    atomic_write(&path, b"different bytes").unwrap();
    assert!(checked_file(&path, &registry.build, Some(&source)).is_err());
}

#[test]
fn collection_requires_exclusive_use_and_dead_owners() {
    let (_temp, registry) = fixture();
    let dir = registry.stage(None).unwrap();
    let path = registry.instance_file(&dir);
    let mut entry = serde_json::to_value(registration(&registry)).unwrap();
    atomic_write(&path, &serde_json::to_vec(&entry).unwrap()).unwrap();
    assert!(retire(&dir, &registry.build, false).is_err());
    entry["owner"]["created"] = serde_json::json!(1);
    atomic_write(&path, &serde_json::to_vec(&entry).unwrap()).unwrap();
    let lease = pin(&dir).unwrap();
    assert!(retire(&dir, &registry.build, false).is_err());
    drop(lease);
    assert!(dir.join(FILES[0]).is_file());
    atomic_write(&dir.join(LEGACY_VIEW), b"legacy view").unwrap();
    retire(&dir, &registry.build, false).unwrap();
    assert!(!dir.exists());
}

pub(super) mod signed;

#[test]
fn previous_runtime_directory_distinguishes_release_layout() {
    let build = "a".repeat(64);
    assert_eq!(generation_directory(&build), Some((build.as_str(), false)));
    assert_eq!(
        generation_directory(&format!("{SPLIT_PREFIX}{build}")),
        Some((build.as_str(), true))
    );
    for invalid in [
        "split-v1-".to_owned(),
        format!("split-v2-{build}"),
        format!("{SPLIT_PREFIX}../{build}"),
        "A".repeat(64),
    ] {
        assert_eq!(generation_directory(&invalid), None);
    }
}

#[test]
fn collection_rejects_unknown_members_without_partially_retiring_a_package() {
    let (_temp, registry) = fixture();
    let dir = registry.stage(None).unwrap();
    let path = registry.instance_file(&dir);
    let mut entry = serde_json::to_value(registration(&registry)).unwrap();
    entry["owner"]["created"] = serde_json::json!(1);
    atomic_write(&path, &serde_json::to_vec(&entry).unwrap()).unwrap();
    let split_marker = dir.join(laztty_win_ipc::package::SIGNATURE);
    atomic_write(&split_marker, b"incompatible material").unwrap();
    assert!(retire(&dir, &registry.build, false).is_err());
    for name in FILES.into_iter().chain([MANIFEST]) {
        assert!(dir.join(name).is_file(), "retirement removed {name}");
    }
    assert!(path.is_file() && split_marker.is_file());
}
