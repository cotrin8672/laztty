use super::*;
use std::fs;

fn temp_entry(source: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    fs::write(&entry, source).unwrap();
    (dir, entry)
}

fn js_string(spec: &str) -> String {
    serde_json::to_string(spec).unwrap()
}

#[test]
fn static_imports_are_read_by_the_parser_not_a_custom_tokenizer() {
    let source = r#"
const s = "\あ";
const t = `C:\利用者`;
const re = /['"`]/;
import { size } from "./dep";
"#;
    assert_eq!(import_specs(source, "laztty.ts"), ["./dep"]);

    let commented = r#"
// import "./line-comment";
/* import "./block-comment"; */
const text = 'import "./single";';
const template = `import "./template";`;
import "./real";
"#;
    assert_eq!(import_specs(commented, "laztty.ts"), ["./real"]);
}

#[test]
fn syntax_errors_leave_import_scanning_to_the_engine() {
    for source in [
        "const = ;\nimport \"./missing\";",
        "const s = \"\\u{zz}\";\nimport \"./missing\";",
    ] {
        assert!(import_specs(source, "laztty.ts").is_empty(), "{source}");
    }
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("broken.ts");
    let source = "import { config } from \"laztty\";\n\nconst = ;\n";
    fs::write(&entry, source).unwrap();
    let error = crate::config::evaluate(&entry, source).err().unwrap();
    let message = format!("{error:#}");
    assert!(
        message.contains("broken.ts") && message.contains('3'),
        "{message}"
    );
}

#[test]
fn require_and_dynamic_import_are_not_static_imports() {
    let source = r#"
import "./static";
function untouched(obj) {
    obj.require("./object-require");
    require("./global-require");
    return import("./dynamic");
}
"#;
    assert_eq!(import_specs(source, "laztty.ts"), ["./static"]);
    let source = "import { config } from \"laztty\";\nfunction untouched(obj) { obj.require(\"./x\"); }\nconfig({});";
    let (_dir, entry) = temp_entry(source);
    load_sources(&entry, source).unwrap();
    crate::config::evaluate(&entry, source).unwrap();
}

#[test]
fn type_only_imports_do_not_need_files() {
    let source = r#"
import type { Shape } from "./missing-shape";
import { type Color } from "./missing-color";
export type { Other } from "./missing-other";
export const value = 1;
"#;
    assert!(
        import_specs(source, "laztty.ts").is_empty(),
        "{:?}",
        import_specs(source, "laztty.ts")
    );
    let source = "import { config } from \"laztty\";\nimport type { Shape } from \"./missing\";\nconfig({});";
    let (_dir, entry) = temp_entry(source);
    let (_, files) = load_sources(&entry, source).unwrap();
    assert_eq!(files.len(), 1);
    crate::config::evaluate(&entry, source).unwrap();
}

#[test]
fn invalid_specifiers_and_resolved_components_are_rejected() {
    for spec in ["./..\\x", "./C:/x", "./\\\\server\\share\\x", "./x\u{7}y"] {
        assert!(invalid_specifier(spec), "{spec:?}");
        let source = format!("import x from {};", js_string(spec));
        let (_dir, entry) = temp_entry(&source);
        let error = load_sources(&entry, &source).err().unwrap();
        assert!(
            format!("{error:#}").contains("escapes configuration folder"),
            "{spec:?}: {error:#}"
        );
    }
    assert_eq!(
        resolve_confined("sub", "./../ok.ts"),
        Some("ok.ts".to_owned())
    );
    assert_eq!(
        resolve_confined("sub", "../ok.ts"),
        Some("ok.ts".to_owned())
    );
    assert_eq!(resolve_confined("", "./.."), None);
    assert_eq!(resolve_confined("C:/evil", "x.ts"), None);
    assert_eq!(resolve_confined("sub", "C:/x"), None);
    assert_eq!(resolve_confined("sub", "./a\\b.ts"), None);
}

#[test]
fn canonical_containment_allows_only_configured_roots() {
    let temp = tempfile::tempdir().unwrap();
    let link_folder = temp.path().join("link-folder");
    let target_folder = temp.path().join("target-folder");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&link_folder).unwrap();
    fs::create_dir_all(&target_folder).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let roots = [
        dunce::canonicalize(&link_folder).unwrap(),
        dunce::canonicalize(&target_folder).unwrap(),
    ];
    let inside_link = dunce::canonicalize(&link_folder).unwrap().join("colors.ts");
    let inside_target = dunce::canonicalize(&target_folder)
        .unwrap()
        .join("colors.ts");
    let outside_file = dunce::canonicalize(&outside).unwrap().join("colors.ts");
    assert!(
        roots
            .iter()
            .any(|root| path_starts_with(&inside_link, root))
    );
    assert!(
        roots
            .iter()
            .any(|root| path_starts_with(&inside_target, root))
    );
    assert!(
        !roots
            .iter()
            .any(|root| path_starts_with(&outside_file, root))
    );
}

#[cfg(windows)]
fn link_directory(link: &Path, target: &Path) {
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "create junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(not(windows))]
fn link_directory(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn junction_or_symlink_outside_the_folder_is_rejected_after_canonicalize() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("config");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.ts"), "export const secret = 1;").unwrap();
    link_directory(&folder.join("link"), &outside);
    let entry = folder.join("laztty.ts");
    let source = "import { secret } from \"./link/secret\";";
    fs::write(&entry, source).unwrap();
    let error = load_sources(&entry, source).err().unwrap();
    assert!(
        format!("{error:#}").contains("escapes configuration folder"),
        "{error:#}"
    );
}

#[test]
fn case_insensitive_import_aliases_are_rejected_with_both_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("Colors.ts");
    fs::write(&colors, "export const size = 14;").unwrap();
    let source = "import { size } from \"./colors\";\nimport { size as cached } from \"./Colors\";";
    let error = load_sources(&entry, source).err().unwrap();
    let message = format!("{error:#}");
    assert!(
        message.contains("./colors") && message.contains("./Colors"),
        "{message}"
    );
}

#[test]
fn a_single_import_spelling_may_differ_from_the_real_file_case() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("Colors.ts");
    fs::write(&colors, "export const size = 14;").unwrap();
    let source = "import { size } from \"./colors\";";
    let (sources, files) = load_sources(&entry, source).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(sources.get("colors.ts").unwrap(), "export const size = 14;");
}

#[test]
fn uppercase_entry_and_import_extensions_are_recognized() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("LAZTTY.TS");
    let colors = dir.path().join("Colors.TS");
    fs::write(&colors, "export const size = 14;").unwrap();
    let source = "import { size } from \"./Colors.TS\";";
    fs::write(&entry, source).unwrap();
    let (sources, files) = load_sources(&entry, source).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(sources.get("Colors.ts").unwrap(), "export const size = 14;");
    assert!(!is_script_path("types.D.TS"));
    let config_source = "import { config } from \"laztty\";\nimport { size } from \"./Colors.TS\";\nconfig({ font: { size } });";
    let cfg = crate::config::evaluate(&entry, config_source).unwrap();
    assert_eq!(cfg.font_size, 14.);
}

#[test]
fn non_relative_imports_report_the_supported_form() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let source = "import fs from \"node:fs\";";
    let error = load_sources(&entry, source).err().unwrap();
    let message = format!("{error:#}");
    assert!(
        message.contains("only relative imports inside the configuration folder are supported"),
        "{message}"
    );
    assert!(
        !message.contains("escapes configuration folder"),
        "{message}"
    );
}

#[cfg(windows)]
#[test]
fn verbatim_entry_path_is_stored_in_normal_form() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    fs::write(&entry, "").unwrap();
    let verbatim = std::fs::canonicalize(&entry).unwrap();
    assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
    let normal = dunce::canonicalize(&entry).unwrap();
    assert_eq!(entry_watch_path(&verbatim), normal);
    let (_, files) = load_sources(&verbatim, "").unwrap();
    assert_eq!(files[0].0, normal);
}

#[test]
fn imports_strip_a_utf8_bom_but_keep_raw_content_for_change_detection() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("colors.ts");
    fs::write(&entry, "import { size } from \"./colors\";").unwrap();
    fs::write(&colors, "\u{feff}export const size = 17;").unwrap();
    let source = "import { size } from \"./colors\";";
    let (sources, files) = load_sources(&entry, source).unwrap();
    assert_eq!(sources.get("colors.ts").unwrap(), "export const size = 17;");
    assert_eq!(files[1].1, "\u{feff}export const size = 17;".as_bytes());
}

#[test]
fn missing_imports_report_candidate_paths_for_recovery_watching() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let source = "import { size } from \"./parts/colors\";";
    fs::write(&entry, source).unwrap();
    let error = load_sources(&entry, source).err().unwrap();
    assert!(
        format!("{error:#}").contains("module not found"),
        "{error:#}"
    );
    let watch = recovery_watch_paths(&entry, source);
    let expected = std::path::absolute(dir.path().join("parts/colors.ts")).unwrap();
    assert!(watch.iter().any(|path| path == &expected), "{watch:?}");
    assert!(watch.contains(&dunce::canonicalize(&entry).unwrap()));
}

#[test]
fn recovery_watch_paths_include_a_broken_existing_import() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let broken = dir.path().join("broken.ts");
    fs::write(&entry, "import { value } from \"./broken\";").unwrap();
    fs::write(&broken, "export const = ;\n").unwrap();
    let source = "import { value } from \"./broken\";";
    let watch = recovery_watch_paths(&entry, source);
    assert!(
        watch.contains(&dunce::canonicalize(&broken).unwrap()),
        "{watch:?}"
    );
}

#[test]
fn entry_and_import_size_and_file_count_limits_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let huge_source = "a".repeat(MAX_FILE_BYTES + 1);
    let error = load_sources(&entry, &huge_source).err().unwrap();
    assert!(format!("{error:#}").contains("exceeds 1 MiB"), "{error:#}");

    let big = dir.path().join("big.ts");
    fs::write(&big, "a".repeat(MAX_FILE_BYTES + 1)).unwrap();
    let source = "import \"./big\";";
    let error = load_sources(&entry, source).err().unwrap();
    assert!(format!("{error:#}").contains("exceeds 1 MiB"), "{error:#}");

    let count_dir = tempfile::tempdir().unwrap();
    let count_entry = count_dir.path().join("laztty.ts");
    for index in 0..MAX_FILES {
        fs::write(
            count_dir.path().join(format!("f{index}.ts")),
            "export const x = 1;",
        )
        .unwrap();
    }
    let fit = (0..MAX_FILES - 1)
        .map(|index| format!("import \"./f{index}.ts\";"))
        .collect::<Vec<_>>()
        .join("\n");
    let (_, files) = load_sources(&count_entry, &fit).unwrap();
    assert_eq!(files.len(), MAX_FILES);
    let overflow = format!("{fit}\nimport \"./f{}.ts\";", MAX_FILES - 1);
    let error = load_sources(&count_entry, &overflow).err().unwrap();
    assert!(
        format!("{error:#}").contains("exceed 256 files"),
        "{error:#}"
    );
}

#[test]
fn circular_imports_are_loaded_once() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let other = dir.path().join("other.ts");
    fs::write(&other, "import \"./laztty\";\nexport const value = 1;").unwrap();
    let source = "import \"./other\";";
    fs::write(&entry, source).unwrap();
    let (_, files) = load_sources(&entry, source).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].0, dunce::canonicalize(&entry).unwrap());
    assert_eq!(files[1].0, dunce::canonicalize(&other).unwrap());
}

#[test]
fn same_file_imported_from_another_folder_loads_once() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("colors.ts");
    let parts = dir.path().join("parts");
    fs::create_dir_all(&parts).unwrap();
    fs::write(&colors, "export const size = 14;").unwrap();
    fs::write(
        parts.join("theme.ts"),
        "import { size } from \"../colors\";\nexport const themeSize = size + 1;",
    )
    .unwrap();
    let source = "import { size } from \"./colors\";\nimport { themeSize } from \"./parts/theme\";";
    let (sources, files) = load_sources(&entry, source).unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[1].0, dunce::canonicalize(&colors).unwrap());
    assert_eq!(sources.get("colors.ts").unwrap(), "export const size = 14;");
}

#[test]
fn import_specifiers_with_and_without_extension_share_one_module() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("colors.ts");
    fs::write(&colors, "export const size = 14;").unwrap();
    let source =
        "import { size } from \"./colors\";\nimport { size as again } from \"./colors.ts\";";
    let (sources, files) = load_sources(&entry, source).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(sources.get("colors.ts").unwrap(), "export const size = 14;");
}

#[test]
fn reimporting_the_entry_with_different_case_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let other = dir.path().join("other.ts");
    fs::write(&other, "import \"./LAZTTY\";\nexport const value = 1;").unwrap();
    let source = "import \"./other\";";
    fs::write(&entry, source).unwrap();
    let error = load_sources(&entry, source).err().unwrap();
    let message = format!("{error:#}");
    assert!(
        message.contains("./LAZTTY") && message.contains("same file"),
        "{message}"
    );
}

#[cfg(windows)]
#[test]
fn linked_entry_resolves_from_the_link_folder_and_allows_the_entry_target_folder() {
    use std::os::windows::fs::symlink_file;
    let temp = tempfile::tempdir().unwrap();
    let link_dir = temp.path().join("config");
    let target_dir = temp.path().join("dotfiles");
    fs::create_dir_all(&link_dir).unwrap();
    fs::create_dir_all(&target_dir).unwrap();
    let target_entry = target_dir.join("laztty.ts");
    let target_colors = target_dir.join("colors.ts");
    let target_only = target_dir.join("sibling.ts");
    fs::write(
        &target_entry,
        "import { size } from \"./colors\";\nimport { local } from \"./local\";\nexport const total = size + local;",
    )
    .unwrap();
    fs::write(&target_colors, "export const size = 27;").unwrap();
    fs::write(&target_only, "export const sibling = 1;").unwrap();
    fs::write(link_dir.join("local.ts"), "export const local = 3;").unwrap();
    let link_entry = link_dir.join("laztty.ts");
    let link_colors = link_dir.join("colors.ts");
    match symlink_file(&target_entry, &link_entry)
        .and_then(|_| symlink_file(&target_colors, &link_colors))
    {
        Ok(()) => {
            let source = fs::read_to_string(&target_entry).unwrap();
            let (_, files) = load_sources(&link_entry, &source).unwrap();
            assert_eq!(files.len(), 3);
            assert_eq!(files[0].0, dunce::canonicalize(&link_entry).unwrap());
            assert_eq!(files[1].0, dunce::canonicalize(&link_colors).unwrap());
            assert_eq!(
                files[2].0,
                dunce::canonicalize(link_dir.join("local.ts")).unwrap()
            );
        }
        Err(error) if error.raw_os_error() == Some(1314) => {
            let roots = [
                dunce::canonicalize(&link_dir).unwrap(),
                dunce::canonicalize(&target_dir).unwrap(),
            ];
            let target_colors = dunce::canonicalize(&target_only).unwrap();
            assert!(
                roots
                    .iter()
                    .any(|root| path_starts_with(&target_colors, root))
            );
            let existing = link_dir.join("laztty.ts");
            let source = "import \"./sibling\";";
            fs::write(&existing, source).unwrap();
            let error = load_sources(&existing, source).err().unwrap();
            assert!(
                format!("{error:#}").contains("module not found"),
                "{error:#}"
            );
        }
        Err(error) => panic!("create file symlink: {error}"),
    }
}
