use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};

/// The native shell helper must quote arguments identically to ConPTY.
pub fn resume_command_line(image: &Path, argv: &[String]) -> Result<(Vec<u16>, Vec<u16>)> {
    let (first, rest) = argv.split_first().context("missing application")?;
    let mut command = portable_pty::CommandBuilder::new_with_application(image, first)?;
    command.args(rest);
    command.cmdline()
}

/// Resolve against the creator's cwd and PATH. An unresolved bare name passed
/// to CreateProcess would otherwise fall back to the server's search path.
pub(super) fn image(program: &str, cwd: &Path, env: &[(String, String)]) -> Result<PathBuf> {
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "unavailable launch directory: {}",
        cwd.display()
    );
    let path = Path::new(program);
    ensure!(
        !program.is_empty() && !program.contains('\0'),
        "invalid executable name"
    );
    let lookup = |key: &str| {
        env.iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    };
    let extensions: Vec<_> = lookup("PATHEXT")
        .unwrap_or(".EXE")
        .split(';')
        .filter(|ext| ext.starts_with('.') && !ext.contains(['/', '\\', '\0']))
        .collect();
    let resolve = |base: PathBuf| {
        if base.is_file() {
            return Some(base);
        }
        if base.extension().is_none() {
            for extension in &extensions {
                let mut candidate = base.as_os_str().to_owned();
                candidate.push(extension);
                let candidate = PathBuf::from(candidate);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    };
    if path.components().count() != 1 || path.is_absolute() {
        let joined = cwd.join(path);
        ensure!(
            joined.is_absolute(),
            "ambiguous drive-relative executable: {program}"
        );
        return resolve(joined).with_context(|| format!("executable does not exist: {program}"));
    }
    if let Some(paths) = lookup("PATH") {
        for directory in std::env::split_paths(paths) {
            if let Some(image) = resolve(cwd.join(directory).join(path)) {
                return Ok(image);
            }
        }
    }
    if let Some(image) = resolve(cwd.join(path)) {
        return Ok(image);
    }
    bail!("executable not found in launcher's PATH or working directory: {program}")
}
