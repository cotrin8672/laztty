use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, sync::OnceLock};

static BUILD_ID: OnceLock<String> = OnceLock::new();

pub(crate) fn build_id() -> Result<String> {
    if let Some(id) = cached() {
        return Ok(id.clone());
    }
    let executable = std::env::current_exe().context("resolve the laztty executable")?;
    let file =
        File::open(executable).context("open the laztty executable for build identification")?;
    let id = sha256(file).context("calculate the laztty build ID")?;
    Ok(remember(id).clone())
}

pub(super) fn cached() -> Option<&'static String> {
    BUILD_ID.get()
}

pub(super) fn remember(digest: String) -> &'static String {
    BUILD_ID.get_or_init(|| digest)
}

pub(super) fn sha256(mut source: impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(data_encoding::HEXLOWER.encode(&hash.finalize()))
}
