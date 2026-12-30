//! The application parent is shared by workspace storage, signed runtimes and browser components.
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::security::{create_private_directory, verify_user_directory};
use std::{
    io,
    path::{Path, PathBuf},
};

pub(crate) fn local() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").context("missing LOCALAPPDATA")?;
    under(Path::new(&base))
}

pub(crate) fn under(base: &Path) -> Result<PathBuf> {
    ensure!(
        base.is_absolute(),
        "LOCALAPPDATA must be absolute: {}",
        base.display()
    );
    let parent = base.join("laztty");
    check(&parent).map_err(|cause| anyhow::anyhow!(
        "{} cannot be used safely: {cause:#}. Close laztty, rename this folder to keep its contents, then start laztty again.",
        parent.display()))?;
    Ok(parent)
}

fn check(parent: &Path) -> Result<()> {
    if let Err(err) = create_private_directory(parent)
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err.into());
    }
    verify_user_directory(parent)?;
    verify_directory_if_present(&parent.join("workspaces"))
}

// A dangling junction must never be mistaken for a vacant storage slot.
fn verify_directory_if_present(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "unsafe workspace directory: {}",
        path.display()
    );
    Ok(())
}
