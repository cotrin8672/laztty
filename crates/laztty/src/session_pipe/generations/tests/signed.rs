use super::super::*;
use crate::session_pipe::PeerImage;

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/split-runtime-v1.rs"
));

fn signed_fixture() -> Result<(tempfile::TempDir, Registry, PinnedRuntime)> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path();
    fs::write(source.join(MANIFEST), fixture())?;
    fs::write(
        source.join(SIGNATURE),
        data_encoding::HEXLOWER.decode(OPENSSL_SIGNATURE.as_bytes())?,
    )?;
    for name in FILES.into_iter().chain([Role::Server.filename()]) {
        fs::write(source.join(name), name)?;
    }
    let package = PinnedRuntime::installed(&source.join(FILES[0]), Role::Client, &[PIN])?;
    let registry = Registry::lock(
        source.join("runtimes"),
        source.into(),
        package.manifest().generation().into(),
        "a".repeat(64),
    )?;
    Ok((tmp, registry, package))
}

#[test]
fn legacy_collector_cannot_select_split_dirs_or_change_wire_identity() -> Result<()> {
    let (_tmp, registry, source) = signed_fixture()?;
    let staged = registry.stage_split(&source, &[PIN])?;
    let dir = registry.split_dir();
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(name, format!("split-v1-{GENERATION}"));
    // This is the complete directory-name gate used by released collectors.
    assert!(!valid_hash(name));
    assert!(valid_hash(&runtime_name(GENERATION, false)));
    let endpoint = Endpoint::new(Identity::current()?, registry.build.clone(), Scope::Logon)?;
    assert_eq!(endpoint.build, GENERATION);
    assert!(!endpoint.name.contains(SPLIT_PREFIX));
    assert_eq!(super::registration(&registry).owner.build, GENERATION);
    assert_eq!(registry.staged_server(&staged)?, dir);
    // Same bytes are not enough: registration needs the actual pinned staged image.
    assert!(registry.staged_server(&source).is_err());
    Ok(())
}

#[test]
fn signed_staging_recovers_a_partial_copy_but_never_repairs_a_published_set() -> Result<()> {
    let (_tmp, mut registry, source) = signed_fixture()?;
    let dir = registry.split_dir();
    ensure_private_directory(&dir)?;
    let exe = dir.join(Role::Server.filename());
    atomic_write(&exe, Role::Server.filename().as_bytes())?;
    let stage = || registry.stage_split(&source, &[PIN]);
    drop(stage()?);
    let staged = stage()?;
    assert!(fs::write(&exe, "stale").is_err());
    drop(staged);
    atomic_write(&exe, b"stale")?;
    assert!(stage().is_err());
    assert_eq!(fs::read(&exe)?, b"stale");
    fs::remove_file(&exe)?;
    assert!(stage().is_err());
    assert!(!exe.exists());
    registry.build = "0".repeat(64);
    assert!(registry.stage_split(&source, &[PIN]).is_err());
    assert!(!registry.split_dir().exists());
    Ok(())
}

#[test]
fn a_matching_token_cannot_admit_an_unrelated_image_on_either_pipe() -> Result<()> {
    let (_tmp, _registry, package) = signed_fixture()?;
    let local = Identity::current()?;
    for scope in [Scope::Logon, Scope::SshShare] {
        for role in [Role::Client, Role::Server] {
            let expected = PeerImage::Split(&package, role);
            assert!(
                local
                    .check_peer(std::process::id(), scope, expected)
                    .is_err()
            );
        }
    }
    Ok(())
}
