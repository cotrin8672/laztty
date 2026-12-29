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
}

fn request(folder: &Path, specs: &[String]) -> Result<ExecRequest> {
    let input = format!(
        "const packages={},limits={{files:{MAX_FILES},bytes:{MAX_FILE_BYTES}}};\n{}",
        serde_json::to_string(specs)?,
        include_str!("bundle.js")
    );
    Ok(ExecRequest {
        command: [
            "bun.exe",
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
    let output = run_once(request(folder, specs)?)
        .map_err(anyhow::Error::msg)
        .context("bundle installed npm packages with Bun (check bun.exe on PATH)")?;
    serde_json::from_str(&output).context("invalid Bun build response")
}

pub(super) fn load(scan: &mut ScanState<'_>, specs: &[String]) -> Result<()> {
    let folder = dunce::canonicalize(scan.folder)?;
    let modules = folder.join("node_modules");
    for name in ["package.json", "bun.lock"] {
        let path = folder.join(name);
        scan.add_watch(path.clone());
        if path.is_file() {
            let real = dunce::canonicalize(&path)?;
            ensure!(
                path_starts_with(&real, &folder),
                "manifest outside configuration folder"
            );
            scan.files
                .push((real.clone(), read_import_file(&path, &real)?));
        }
    }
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
    ensure!(
        scan.files.len() + bundle.files.len() <= MAX_FILES,
        "configuration imports exceed {MAX_FILES} files"
    );
    for path in bundle.files {
        let real = dunce::canonicalize(&path)?;
        ensure!(
            path_starts_with(&real, modules),
            "package file outside configuration node_modules: {}",
            path.display()
        );
        scan.add_watch(real.clone());
        scan.files
            .push((real.clone(), read_import_file(&path, &real)?));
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
mod tests {
    use super::*;
    use crate::config::script::load::{ScanState, scan};
    use std::fs;

    #[test]
    fn package_paths_and_virtual_modules_are_confined() {
        for spec in ["@scope/icons/terminal", "clsx", "thing.js/helpers.mjs"] {
            assert!(package(spec), "{spec}");
        }
        for spec in [
            "node:fs",
            "bun:test",
            "@self/x",
            "@rune/ui",
            "foo/../file",
            "foo//bar",
            "/tmp",
            "@scope",
            "laztty",
            "./index",
            "@a/..",
            "foo?bar",
        ] {
            assert!(!package(spec), "{spec}");
        }
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("config.ts");
        fs::write(dir.path().join("package.json"), "{}").unwrap();
        let missing = scan(&entry, "import x from 'missing'; import y from 'missing';");
        assert!(missing.error.unwrap().to_string().contains("bun add"));
        assert!(
            missing
                .watch
                .iter()
                .any(|p| p.ends_with("node_modules/missing/package.json"))
        );
        let folder = dunce::canonicalize(dir.path()).unwrap();
        let modules = folder.join("node_modules");
        fs::create_dir_all(&modules).unwrap();
        let input = modules.join("index.js");
        fs::write(&input, "module.exports = 42;").unwrap();
        let mut state = ScanState::new(&folder, vec![folder.clone()], entry.clone());
        let specs = vec!["demo".to_string()];
        let command = request(&folder, &specs).unwrap();
        assert!(command.command.iter().any(|arg| arg == "--no-install"));
        assert!(command.stdin.unwrap().contains(r#"packages=["demo"]"#));
        state.start_entry(
            "config.ts".into(),
            entry.clone(),
            "import value from \"demo\"; if (value !== 42) throw Error(\"default import\");",
        );
        let fixture = |file: PathBuf| Bundle {
            source: "export const p0 = {default:42};".into(),
            files: vec![file],
        };
        fs::write(&entry, "").unwrap();
        assert!(install(&mut state, &specs, &modules, fixture(entry)).is_err());
        install(&mut state, &specs, &modules, fixture(input.clone())).unwrap();
        assert!(state.watch.contains(&input));
        crate::config::script::build_loaded(state.sources.clone(), None).unwrap();
        assert!(state.sources.get(&module("demo")).unwrap().contains(".p0"));
    }

    #[test]
    #[ignore = "requires Bun on PATH"]
    fn bun_installed_packages() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let package = folder.join("node_modules/@demo/icons");
        let dep = folder.join("node_modules/helper");
        fs::create_dir_all(&package).unwrap();
        fs::create_dir_all(&dep).unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"name":"@demo/icons","exports":{"./terminal":"./terminal.mjs"}}"#,
        )
        .unwrap();
        fs::write(
            package.join("terminal.mjs"),
            "import n from 'helper'; export const width = n+1;",
        )
        .unwrap();
        fs::write(
            dep.join("package.json"),
            r#"{"name":"helper","main":"index.cjs"}"#,
        )
        .unwrap();
        fs::write(dep.join("index.cjs"), "module.exports=18;").unwrap();
        fs::write(
            folder.join("local.ts"),
            "export {width} from '@demo/icons/terminal';",
        )
        .unwrap();
        let source = r#"import {config} from "laztty"; import {width} from "./local"; import n from "helper"; config({font:{size:width+n-18}});"#;
        let path = folder.join("config.ts");
        let cfg = crate::config::evaluate(&path, source).unwrap();
        assert_eq!(cfg.font_size, 19.);
        fs::write(dep.join("index.cjs"), "module.exports=19;").unwrap();
        assert_eq!(
            crate::config::evaluate(&path, source).unwrap().font_size,
            21.
        );
        for invalid in [
            "module.exports=require('node:fs');",
            "module.exports=require('../../outside.js');",
        ] {
            fs::write(folder.join("outside.js"), "module.exports = 19;").unwrap();
            fs::write(dep.join("index.cjs"), invalid).unwrap();
            let failure = scan(&path, source)
                .error
                .expect("reject unconfined imports");
            assert!(format!("{failure:#}").contains("Bun exited"), "{failure:#}");
        }
    }

    #[test]
    #[ignore = "requires bun add @iconify-icons/lucide clsx in LAZTTY_BUN_FIXTURE"]
    fn bun_iconify() {
        let folder = PathBuf::from(std::env::var_os("LAZTTY_BUN_FIXTURE").unwrap());
        let src = r#"import {config} from "laztty";
import terminal from "@iconify-icons/lucide/terminal";
import {clsx} from "clsx";
if (!terminal.body.includes("<path") || clsx("a", "b") !== "a b") throw Error("unexpected package output");
config({font:{size:terminal.width}});"#;
        let cfg = crate::config::evaluate(&folder.join("config.ts"), src).unwrap();
        assert_eq!(cfg.font_size, 24.);
    }
}
