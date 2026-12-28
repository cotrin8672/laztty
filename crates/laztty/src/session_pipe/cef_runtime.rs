//! The signed client carries the sidecar inventory. A retained client therefore
//! authenticates its own Chromium version even after the installed app updates.
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::package::pin_file;
use std::{
    fs::{self, File},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[cfg(feature = "client")]
mod client;
#[cfg(feature = "client")]
pub(crate) use client::{executable, stage};

const HOST: &str = "laztty-cef.exe";
const DLL: &str = "laztty-cef.dll";
// Older retained clients have their own inventory. Never delete an unknown
// file during retirement, even if it happens to end with ".pak".
const LOCALES: &str = "af am ar bg bn ca cs da de el en-GB en-US es-419 es et fa fi fil fr gu
he hi hr hu id it ja kn ko lt lv ml mr ms nb nl pl pt-BR pt-PT ro ru sk sl sr sv
sw ta te th tr uk ur vi zh-CN zh-TW";

fn known(name: &str) -> bool {
    matches!(
        name,
        HOST | DLL
            | "chrome_100_percent.pak"
            | "chrome_200_percent.pak"
            | "chrome_elf.dll"
            | "d3dcompiler_47.dll"
            | "dxcompiler.dll"
            | "icudtl.dat"
            | "libcef.dll"
            | "resources.pak"
            | "v8_context_snapshot.bin"
            | "vk_swiftshader_icd.json"
            | "vk_swiftshader.dll"
            | "vulkan-1.dll"
            | "CREDITS.html"
            | "CEF-LICENSE.txt"
            | "cef-rs-LICENSE.txt"
    ) || name
        .strip_prefix("locales/")
        .and_then(|s| s.strip_suffix(".pak"))
        .is_some_and(|locale| {
            let locale = match locale.split_once('_') {
                Some((base, "FEMININE" | "MASCULINE" | "NEUTER")) => base,
                Some(_) => return false,
                None => locale,
            };
            LOCALES
                .split_ascii_whitespace()
                .any(|known| known == locale)
        })
}

fn directory(path: &Path) -> Result<File> {
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "invalid CEF directory {}",
        path.display()
    );
    Ok(file)
}

// Hold both directory handles while the caller inspects their members.
fn directories(root: &Path) -> Result<[File; 2]> {
    Ok([directory(root)?, directory(&root.join("locales"))?])
}

fn files(root: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for prefix in ["", "locales/"] {
        for item in fs::read_dir(root.join(prefix))? {
            let item = item?;
            let name = item.file_name();
            if prefix.is_empty() && name == "locales" {
                continue;
            }
            let name = format!("{prefix}{}", name.to_str().context("invalid CEF filename")?);
            ensure!(known(&name), "unexpected CEF file {name}");
            names.push(name);
        }
    }
    Ok(names)
}

#[cfg(feature = "server")]
pub(super) fn retire(root: &Path) -> Result<()> {
    use laztty_win_ipc::security::{verify_private_directory, verify_private_file};
    let guards = directories(root)?;
    verify_private_directory(root)?;
    verify_private_directory(&root.join("locales"))?;
    let names = files(root)?;
    for name in &names {
        verify_private_file(&pin_file(&root.join(name))?)?;
    }
    for name in names {
        fs::remove_file(root.join(name))?;
    }
    drop(guards);
    fs::remove_dir(root.join("locales"))?;
    fs::remove_dir(root)?;
    Ok(())
}
