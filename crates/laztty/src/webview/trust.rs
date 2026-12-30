//! Resolve the sidecar relative to the verified GUI image, including when an
//! old client was launched from the retained session generation.
use crate::session_pipe::{Role, cef_runtime, role_path};
use anyhow::{Context, Result};
use std::path::PathBuf;

pub(super) fn executable() -> Result<PathBuf> {
    let client = role_path(Role::Client)?;
    let dir = client
        .parent()
        .context("missing GUI directory")?
        .join("cef");
    cef_runtime::executable(dir)
}
