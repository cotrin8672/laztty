use anyhow::{Context, Result, ensure};
use laztty_win_ipc::{
    package::{PinnedRuntime, Role},
    process::ProcessQuery,
};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub(super) use laztty_win_ipc::package::sha256;

static BUILD_ID: OnceLock<String> = OnceLock::new();
static PACKAGE: OnceLock<PinnedRuntime> = OnceLock::new();

// Never infer packaging mode from a removable file or a process environment.
pub(super) const SPLIT: bool = cfg!(any(not(feature = "server"), feature = "server-bin"));
const APPROVED_KEYS: &[[u8; 32]] = &[[
    0x02, 0x17, 0xde, 0xa0, 0x12, 0xf7, 0x5c, 0x85, 0x1c, 0x8c, 0x11, 0x7e, 0xfa, 0x26, 0x77, 0x1f,
    0x6b, 0x17, 0x3a, 0x41, 0x95, 0xc2, 0x14, 0x9a, 0x53, 0xa2, 0xec, 0xb5, 0x72, 0x70, 0x39, 0x53,
]];
const FIXTURE: Option<&str> = option_env!("LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY");
const _: () = assert!(
    !SPLIT || cfg!(debug_assertions) || FIXTURE.is_none(),
    "fixture trust cannot be used in release builds"
);

fn fixture_key(hex: &str) -> Option<[u8; 32]> {
    let mut key = [0; 32];
    (hex.len() == 64
        && data_encoding::HEXLOWER
            .decode_mut(hex.as_bytes(), &mut key)
            .is_ok())
    .then_some(key)
}

pub(super) fn pins() -> &'static [[u8; 32]] {
    static KEY: OnceLock<Option<[u8; 32]>> = OnceLock::new();
    if let Some(hex) = FIXTURE {
        // Test and production trust sets never overlap.
        return KEY.get_or_init(|| fixture_key(hex)).as_slice();
    }
    APPROVED_KEYS
}

pub(super) fn split() -> Result<Option<&'static PinnedRuntime>> {
    if !SPLIT {
        return Ok(None);
    }
    ensure!(
        !cfg!(all(feature = "server-bin", feature = "client")),
        "mixed executable roles"
    );
    if let Some(package) = PACKAGE.get() {
        return Ok(Some(package));
    }
    let role = if cfg!(feature = "server-bin") {
        Role::Server
    } else {
        Role::Client
    };
    let image = ProcessQuery::open(std::process::id())?.image_path()?;
    let package = PinnedRuntime::installed(Path::new(&image), role, pins())?;
    Ok(Some(PACKAGE.get_or_init(|| package)))
}

pub(crate) fn role_path(role: Role) -> Result<PathBuf> {
    match split()? {
        Some(package) => Ok(package.path(role)),
        None => Ok(std::env::current_exe()?),
    }
}

pub(crate) fn hook_peer(path: &Path, role: Role) -> bool {
    match split() {
        Ok(Some(package)) => package.require_local_image(path, role).is_ok(),
        // Peers report their image through this query; current_exe may be spelled differently.
        Ok(None) => ProcessQuery::open(std::process::id())
            .and_then(|process| process.image_path())
            .is_ok_and(|image| Path::new(&image) == path),
        Err(_) => false,
    }
}

pub(crate) fn build_id() -> Result<String> {
    if let Some(package) = split()? {
        return Ok(package.manifest().generation().to_owned());
    }
    if let Some(id) = BUILD_ID.get() {
        return Ok(id.clone());
    }
    let executable = std::env::current_exe().context("resolve the laztty executable")?;
    let file =
        File::open(executable).context("open the laztty executable for build identification")?;
    let id = sha256(file).context("calculate the laztty build ID")?;
    Ok(BUILD_ID.get_or_init(|| id).clone())
}

#[test]
fn fixture_input_is_one_canonical_public_key() {
    let encoded = "ab".repeat(32);
    assert_eq!(fixture_key(&encoded), Some([0xab; 32]));
    for invalid in [
        "",
        &encoded[..62],
        &encoded.to_uppercase(),
        &format!("{encoded}0"),
    ] {
        assert_eq!(fixture_key(invalid), None);
    }
}
