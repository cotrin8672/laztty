use super::*;
use crate::session_wire as wire;

pub(super) fn fixture() -> (tempfile::TempDir, Registry) {
    let temp = tempfile::tempdir().unwrap();
    let registry =
        Registry::lock(temp.path().join("runtimes"), "b".repeat(64), "a".repeat(64)).unwrap();
    (temp, registry)
}

fn legacy_dir(registry: &Registry) -> PathBuf {
    let dir = registry.root.join(&registry.build);
    ensure_private_directory(&dir).unwrap();
    for name in FILES.into_iter().chain([MANIFEST]) {
        atomic_write(&dir.join(name), name.as_bytes()).unwrap();
    }
    dir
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
    let registry = Registry::lock(root, "build".into(), "login".into())?;
    verify_private_directory(&registry.root)?;
    assert_eq!(directory_owner_sid(&parent)?, "S-1-5-32-544");
    assert_eq!(
        directory_owner_sid(&registry.root)?,
        laztty_win_ipc::security::current_user_sid()?
    );
    Ok(())
}

pub(super) fn registration(registry: &Registry) -> Registration {
    Registration {
        wire: wire::VERSION,
        owner: Owner::current(&registry.build, "instance", "endpoint").unwrap(),
    }
}

#[test]
fn collection_requires_exclusive_use_and_dead_owners() {
    let (_temp, registry) = fixture();
    let dir = legacy_dir(&registry);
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
    assert!(!valid_hash(&"../".repeat(24)));
}

#[test]
fn collection_keeps_the_current_generation_and_removes_a_stopped_0_5_directory() {
    let (_temp, registry) = fixture();
    let mut entry = serde_json::to_value(registration(&registry)).unwrap();
    entry["owner"]["created"] = serde_json::json!(1);
    let entry = serde_json::to_vec(&entry).unwrap();
    let old = legacy_dir(&registry);
    let current = registry.split_dir();
    ensure_private_directory(&current).unwrap();
    for dir in [&old, &current] {
        atomic_write(&registry.instance_file(dir), &entry).unwrap();
    }
    registry.retire_others().unwrap();
    assert!(!old.exists());
    assert!(registry.instance_file(&current).is_file());
}

#[test]
fn collection_rejects_unknown_members_without_partially_retiring_a_package() {
    let (_temp, registry) = fixture();
    let dir = legacy_dir(&registry);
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
