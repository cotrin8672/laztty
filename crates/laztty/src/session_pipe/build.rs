use anyhow::{Context, Result, ensure};
use std::{fs::File, io::Read, ptr, sync::OnceLock};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash,
    BCryptFinishHash, BCryptHashData,
};

static BUILD_ID: OnceLock<String> = OnceLock::new();

pub(crate) fn build_id() -> Result<String> {
    if let Some(id) = BUILD_ID.get() {
        return Ok(id.clone());
    }
    let executable = std::env::current_exe().context("resolve the laztty executable")?;
    let file =
        File::open(executable).context("open the laztty executable for build identification")?;
    let id = sha256(file).context("calculate the laztty build ID")?;
    Ok(BUILD_ID.get_or_init(|| id).clone())
}

pub(super) fn sha256(mut source: impl Read) -> Result<String> {
    let mut handle = ptr::null_mut();
    let status = unsafe {
        BCryptCreateHash(
            BCRYPT_SHA256_ALG_HANDLE,
            &mut handle,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
            0,
        )
    };
    ensure!(status >= 0, "create SHA-256 hash ({status:#x})");
    let hash = Hash(handle);
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let status = unsafe { BCryptHashData(hash.0, buffer.as_ptr(), count as u32, 0) };
        ensure!(status >= 0, "update SHA-256 hash ({status:#x})");
    }
    let mut digest = [0; 32];
    let status = unsafe { BCryptFinishHash(hash.0, digest.as_mut_ptr(), digest.len() as u32, 0) };
    ensure!(status >= 0, "finish SHA-256 hash ({status:#x})");
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Hash(BCRYPT_HASH_HANDLE);

impl Drop for Hash {
    fn drop(&mut self) {
        unsafe { BCryptDestroyHash(self.0) };
    }
}
