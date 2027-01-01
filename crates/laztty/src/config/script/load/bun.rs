//! Resolve installed packages in a single bounded Bun subprocess. Only generated
//! source runs in PsychoScript; Bun never runs the user's configuration.
use super::{MAX_FILE_BYTES, MAX_FILES, ScanState, path_starts_with, read_import_file};
use crate::config::script::exec::{ExecRequest, run_once};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const BUNDLE: &str = "__laztty_packages.js";

pub(super) fn package(spec: &str) -> bool {
    let mut parts = spec.split('/');
    let first = parts.next().unwrap_or_default();
    let valid = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    if let Some(scope) = first.strip_prefix('@') {
        if scope == "self" || scope == "rune" || !valid(scope) || !parts.next().is_some_and(valid) {
            return false;
        }
    } else if first == "laztty" || first.starts_with('.') || !valid(first) {
        return false;
    }
    parts.all(valid)
}

pub(super) fn module(spec: &str) -> String {
    format!("__laztty_npm/{spec}.js")
}

#[derive(serde::Deserialize)]
struct Bundle {
    source: String,
    files: Vec<PathBuf>,
    error: Option<String>,
}

fn bun_path(search: &std::ffi::OsStr) -> Result<String> {
    std::env::split_paths(search)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("bun.exe"))
        .find(|exe| exe.is_file())
        .and_then(|exe| exe.into_os_string().into_string().ok())
        .context("bun.exe not found in absolute PATH entries")
}

fn request(folder: &Path, specs: &[String], bun: &str) -> Result<ExecRequest> {
    let input = format!(
        "const packages={},limits={{files:{MAX_FILES},bytes:{MAX_FILE_BYTES}}};\n{}",
        serde_json::to_string(specs)?,
        include_str!("bundle.js")
    );
    Ok(ExecRequest {
        command: [
            bun,
            "--config=NUL",
            "--no-env-file",
            "--no-install",
            "--no-macros",
            "-",
        ]
        .map(str::to_owned)
        .to_vec(),
        cwd: Some(
            folder
                .to_str()
                .context("Bun requires a UTF-8 path")?
                .to_owned(),
        ),
        env: vec![],
        stdin: Some(input),
        timeout: Duration::from_secs(10),
    })
}

fn build(folder: &Path, specs: &[String]) -> Result<Bundle> {
    let bun = bun_path(&std::env::var_os("PATH").unwrap_or_default())?;
    let output = run_once(request(folder, specs, &bun)?)
        .map_err(anyhow::Error::msg)
        .context("bundle installed npm packages with Bun (check bun.exe on PATH)")?;
    serde_json::from_str(&output).context("invalid Bun build response")
}

fn track(scan: &mut ScanState<'_>, path: &Path, real: PathBuf) -> Result<()> {
    scan.add_watch(real.clone());
    if !scan
        .files
        .iter()
        .any(|(file, _)| crate::watch::paths_equal(file, &real))
    {
        ensure!(
            scan.files.len() < MAX_FILES,
            "configuration imports exceed {MAX_FILES} files"
        );
        let bytes = read_import_file(path, &real)?;
        scan.files.push((real, bytes));
    }
    Ok(())
}

// Resolution reads only node_modules, whose files Bun reports and `install`
// tracks. The root manifests just signal `bun add`, so watch them without
// reading: a large bun.lock must not count toward the file or size limits.
fn watch_manifests(scan: &mut ScanState<'_>, folder: &Path) {
    for name in ["package.json", "bun.lock"] {
        scan.add_watch(folder.join(name));
    }
}

pub(super) fn load(scan: &mut ScanState<'_>, specs: &[String]) -> Result<()> {
    let folder = dunce::canonicalize(scan.folder)?;
    let modules = folder.join("node_modules");
    watch_manifests(scan, &folder);
    for spec in specs {
        let count = if spec.starts_with('@') { 2 } else { 1 };
        let manifest = modules
            .join(spec.split('/').take(count).collect::<PathBuf>())
            .join("package.json");
        scan.add_watch(manifest.clone());
        ensure!(
            manifest.is_file(),
            "npm package {spec:?} is missing; run bun add in {}",
            folder.display()
        );
    }
    let bundle = build(&folder, specs)?;
    install(scan, specs, &modules, bundle)
}

fn install(
    scan: &mut ScanState<'_>,
    specs: &[String],
    modules: &Path,
    bundle: Bundle,
) -> Result<()> {
    ensure!(
        bundle.source.len() <= MAX_FILE_BYTES,
        "Bun bundle exceeds 1 MiB"
    );
    ensure!(bundle.files.len() <= MAX_FILES, "too many package files");
    for path in bundle.files {
        let real = dunce::canonicalize(&path)?;
        ensure!(
            path_starts_with(&real, modules),
            "package file outside configuration node_modules: {}",
            path.display()
        );
        track(scan, &path, real)?;
    }
    if let Some(error) = bundle.error {
        anyhow::bail!("Bun build failed: {error}");
    }
    ensure!(
        scan.sources.get(BUNDLE).is_none(),
        "reserved module {BUNDLE}"
    );
    scan.sources.insert(BUNDLE, bundle.source);
    for (i, spec) in specs.iter().enumerate() {
        let name = module(spec);
        ensure!(scan.sources.get(&name).is_none(), "reserved module {name}");
        scan.sources.insert(
            &name,
            // PsychoScript's default import unwraps .default only on marked ES modules.
            format!("Object.assign(exports, require(\"@self/{BUNDLE}\").p{i}); exports.__esModule = true;"),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
