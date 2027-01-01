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
    fs::write(folder.join("bun.exe"), []).unwrap();
    let search = std::env::join_paths([Path::new("."), folder.as_path()]).unwrap();
    let bun = bun_path(&search).unwrap();
    let command = request(&folder, &specs, &bun).unwrap();
    assert_eq!(Path::new(&command.command[0]), folder.join("bun.exe"));
    assert!(command.command.iter().any(|arg| arg == "--no-install"));
    assert!(command.stdin.unwrap().contains(r#"packages=["demo"]"#));
    state.start_entry(
        "config.ts".into(),
        entry.clone(),
        "import value from \"demo\"; if (value !== 42) throw Error(\"default import\");",
    );
    let fixture = |file: PathBuf| Bundle {
        source: "export const p0 = {default:42};".into(),
        files: vec![file.clone(), file],
        error: None,
    };
    fs::write(&entry, "").unwrap();
    assert!(install(&mut state, &specs, &modules, fixture(entry)).is_err());
    install(&mut state, &specs, &modules, fixture(input.clone())).unwrap();
    assert!(state.watch.contains(&input));
    assert_eq!(state.files.len(), 2);
    crate::config::script::build_loaded(state.sources.clone(), None).unwrap();
    assert!(state.sources.get(&module("demo")).unwrap().contains(".p0"));
}

#[test]
fn root_manifests_are_watched_but_never_count_toward_limits() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dunce::canonicalize(dir.path()).unwrap();
    let entry = folder.join("config.ts");
    fs::write(folder.join("package.json"), "{}").unwrap();
    fs::write(folder.join("bun.lock"), vec![b' '; MAX_FILE_BYTES + 1]).unwrap();
    let mut state = ScanState::new(&folder, vec![folder.clone()], entry.clone());
    let files = state.files.len();
    watch_manifests(&mut state, &folder);
    assert_eq!(state.files.len(), files);
    for name in ["package.json", "bun.lock"] {
        assert!(state.watch.contains(&folder.join(name)), "{name}");
    }
    assert!(state.error.is_none());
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
    fs::write(&path, source).unwrap();
    let options = crate::options::Options::parse(
        [
            "--config-file".to_owned(),
            path.to_str().unwrap().to_owned(),
        ]
        .into_iter(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(options.font_size, 19.);
    assert!(options.config_is_unchanged());
    fs::write(dep.join("index.cjs"), "module.exports=19;").unwrap();
    assert!(!options.config_is_unchanged());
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
        let failed = scan(&path, source);
        assert!(
            failed
                .watch
                .contains(&dunce::canonicalize(dep.join("index.cjs")).unwrap())
        );
        let failure = failed.error.expect("reject unconfined imports");
        assert!(
            format!("{failure:#}").contains("Bun build failed"),
            "{failure:#}"
        );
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
