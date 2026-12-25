use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, anyhow};
use oxc_allocator::Allocator;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;
use rune_psychoscript::Sources;

use super::{MAX_FILE_BYTES, MAX_FILES};

#[cfg(test)]
mod tests;

pub(super) fn load_sources(path: &Path, source: &str) -> Result<(Sources, Vec<(PathBuf, String)>)> {
    let scan = scan(path, source);
    if let Some(error) = scan.error {
        return Err(error);
    }
    Ok((scan.sources, scan.files))
}

pub(crate) fn recovery_watch_paths(path: &Path, source: &str) -> Vec<PathBuf> {
    scan(path, source).watch
}

pub(crate) fn entry_watch_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned())
}

struct Scan {
    sources: Sources,
    files: Vec<(PathBuf, String)>,
    watch: Vec<PathBuf>,
    error: Option<anyhow::Error>,
}

fn record_error(slot: &mut Option<anyhow::Error>, error: anyhow::Error) {
    if slot.is_none() {
        *slot = Some(error);
    }
}

fn scan(path: &Path, source: &str) -> Scan {
    let folder = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let folder_abs = std::path::absolute(folder).unwrap_or_else(|_| folder.to_owned());
    let folder_real = std::fs::canonicalize(&folder_abs).unwrap_or_else(|_| folder_abs.clone());
    let entry_path = entry_watch_path(path);
    let mut roots = vec![folder_real];
    if let Some(parent) = entry_path.parent()
        && !roots
            .iter()
            .any(|root| path_starts_with(parent, root) && path_starts_with(root, parent))
    {
        roots.push(parent.to_owned());
    }

    let mut watch = Vec::new();
    let mut watch_seen = HashSet::new();
    let mut add_watch = |candidate: PathBuf| {
        if watch_seen.insert(path_key(&candidate)) {
            watch.push(candidate);
        }
    };
    add_watch(entry_path.clone());

    let Some(entry_name) = path.file_name().and_then(|name| name.to_str()) else {
        return Scan {
            sources: Sources::new(),
            files: Vec::new(),
            watch,
            error: Some(anyhow!("configuration file name is not valid UTF-8")),
        };
    };
    if source.len() > MAX_FILE_BYTES {
        return Scan {
            sources: Sources::new(),
            files: Vec::new(),
            watch,
            error: Some(anyhow!(
                "configuration file exceeds 1 MiB: {}",
                path.display()
            )),
        };
    }

    let entry_name = entry_name.to_owned();
    let mut sources = Sources::new().with(&entry_name, source).entry(&entry_name);
    let mut files = vec![(entry_path, source.to_owned())];
    let mut seen = HashMap::new();
    seen.insert(path_key(&files[0].0), source.to_owned());
    let mut queue = vec![(entry_name, source.to_owned())];
    let mut index = 0;
    let mut error = None;

    while index < queue.len() {
        let (from_file, text) = queue[index].clone();
        index += 1;
        for spec in import_specs(&text, &from_file) {
            if invalid_specifier(&spec) {
                record_error(
                    &mut error,
                    anyhow!("{from_file}: import escapes configuration folder: {spec:?}"),
                );
                continue;
            }
            if !(spec.starts_with("./") || spec.starts_with("../")) {
                continue;
            }
            let from_dir = parent_dir(&from_file);
            let Some(resolved) = resolve_confined(from_dir, &spec) else {
                record_error(
                    &mut error,
                    anyhow!("{from_file}: import escapes configuration folder: {spec:?}"),
                );
                continue;
            };
            let Some(found) = find_file(folder, &resolved) else {
                record_error(
                    &mut error,
                    anyhow!("{from_file}: module not found: {spec:?}"),
                );
                for candidate in candidate_paths(&resolved) {
                    let candidate = folder.join(candidate);
                    add_watch(std::path::absolute(&candidate).unwrap_or(candidate));
                }
                continue;
            };
            let file_path = folder.join(&found);
            let real = match std::fs::canonicalize(&file_path) {
                Ok(real) => real,
                Err(cause) => {
                    record_error(
                        &mut error,
                        anyhow::Error::new(cause).context(format!("read {}", file_path.display())),
                    );
                    add_watch(
                        std::path::absolute(&file_path).unwrap_or_else(|_| file_path.clone()),
                    );
                    continue;
                }
            };
            if !roots.iter().any(|root| path_starts_with(&real, root)) {
                record_error(
                    &mut error,
                    anyhow!("{from_file}: import escapes configuration folder: {spec:?}"),
                );
                continue;
            }
            add_watch(real.clone());
            let key = path_key(&real);
            if let Some(imported) = seen.get(&key) {
                if sources.get(&found).is_none() {
                    sources.insert(&found, imported.clone());
                }
                continue;
            }
            if files.len() >= MAX_FILES {
                record_error(
                    &mut error,
                    anyhow!("configuration imports exceed {MAX_FILES} files"),
                );
                continue;
            }
            let metadata = match std::fs::metadata(&file_path) {
                Ok(metadata) => metadata,
                Err(cause) => {
                    record_error(
                        &mut error,
                        anyhow::Error::new(cause).context(format!("read {}", file_path.display())),
                    );
                    continue;
                }
            };
            if metadata.len() > MAX_FILE_BYTES as u64 {
                record_error(
                    &mut error,
                    anyhow!("configuration file exceeds 1 MiB: {}", file_path.display()),
                );
                continue;
            }
            let imported = match std::fs::read_to_string(&file_path) {
                Ok(imported) => imported,
                Err(cause) => {
                    record_error(
                        &mut error,
                        anyhow::Error::new(cause).context(format!("read {}", file_path.display())),
                    );
                    continue;
                }
            };
            if imported.len() > MAX_FILE_BYTES {
                record_error(
                    &mut error,
                    anyhow!("configuration file exceeds 1 MiB: {}", file_path.display()),
                );
                continue;
            }
            let stripped = imported.trim_start_matches('\u{feff}').to_owned();
            seen.insert(key, stripped.clone());
            sources.insert(&found, stripped.clone());
            files.push((real, imported));
            queue.push((found, stripped));
        }
    }

    Scan {
        sources,
        files,
        watch,
        error,
    }
}

fn invalid_specifier(spec: &str) -> bool {
    spec.chars()
        .any(|ch| ch == '\\' || ch == ':' || ch.is_control())
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) => &path[..index],
        None => "",
    }
}

fn resolve_confined(base_dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = base_dir
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if !parts.iter().all(|part| is_normal_name(part)) {
        return None;
    }
    for segment in spec.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => {
                if !is_normal_name(other) {
                    return None;
                }
                parts.push(other);
            }
        }
    }
    if parts.is_empty() || !parts.iter().all(|part| is_normal_name(part)) {
        return None;
    }
    Some(parts.join("/"))
}

fn is_normal_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|ch| ch == '\\' || ch == ':' || ch.is_control())
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn is_script_path(path: &str) -> bool {
    path.ends_with(".js")
        || path.ends_with(".jsx")
        || path.ends_with(".tsx")
        || (path.ends_with(".ts") && !path.ends_with(".d.ts"))
        || path.ends_with(".json")
}

const SUFFIXES: [&str; 13] = [
    ".js",
    ".ts",
    ".tsx",
    ".jsx",
    "/index.js",
    "/index.ts",
    "/index.tsx",
    "/index.jsx",
    "/init.js",
    "/init.ts",
    "/init.tsx",
    "/init.jsx",
    ".json",
];

fn candidate_paths(base: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    if is_script_path(base) {
        candidates.push(base.to_owned());
    }
    if let Some(stem) = base.strip_suffix(".js") {
        for ext in [".ts", ".tsx", ".jsx"] {
            candidates.push(format!("{stem}{ext}"));
        }
    } else if let Some(stem) = base.strip_suffix(".jsx") {
        candidates.push(format!("{stem}.tsx"));
    } else if !(base.ends_with(".ts") || base.ends_with(".tsx") || base.ends_with(".json")) {
        for suffix in SUFFIXES {
            candidates.push(format!("{base}{suffix}"));
        }
    }
    candidates
}

fn find_file(folder: &Path, base: &str) -> Option<String> {
    candidate_paths(base)
        .into_iter()
        .find(|candidate| is_script_path(candidate) && folder.join(candidate).is_file())
}

fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text.into_owned()
    }
}

fn path_starts_with(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut path_parts = path.components();
        for base_part in base.components() {
            let Some(path_part) = path_parts.next() else {
                return false;
            };
            if path_part.as_os_str().to_string_lossy().to_lowercase()
                != base_part.as_os_str().to_string_lossy().to_lowercase()
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

fn import_specs(source: &str, file: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let source_type = if file.ends_with(".tsx") {
        SourceType::tsx()
    } else if file.ends_with(".jsx") {
        SourceType::unambiguous().with_jsx(true)
    } else if file.ends_with(".ts") {
        SourceType::ts()
    } else {
        SourceType::unambiguous()
    };
    let parsed = Parser::new(&allocator, source, source_type)
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            enable_ident_hashes: false,
            ..Default::default()
        })
        .parse();
    if !parsed.diagnostics.is_empty() {
        return Vec::new();
    }
    let record = &parsed.module_record;
    let mut specs = Vec::new();
    for (name, occurrences) in record.requested_modules.iter() {
        let mut first_span = u32::MAX;
        let mut has_value = false;
        for occurrence in occurrences.iter() {
            first_span = first_span.min(occurrence.span.start);
            if occurrence.is_type {
                continue;
            }
            let type_only = if occurrence.is_import {
                let mut matched = false;
                let mut only_type = true;
                for entry in record.import_entries.iter() {
                    if entry.statement_span == occurrence.statement_span
                        && entry.module_request.span == occurrence.span
                    {
                        matched = true;
                        if !entry.is_type {
                            only_type = false;
                            break;
                        }
                    }
                }
                matched && only_type
            } else {
                let mut matched = false;
                let mut only_type = true;
                for entry in record
                    .local_export_entries
                    .iter()
                    .chain(record.indirect_export_entries.iter())
                    .chain(record.star_export_entries.iter())
                {
                    if let Some(request) = &entry.module_request
                        && request.span == occurrence.span
                    {
                        matched = true;
                        if !entry.is_type {
                            only_type = false;
                            break;
                        }
                    }
                }
                matched && only_type
            };
            if !type_only {
                has_value = true;
                break;
            }
        }
        if has_value {
            specs.push((first_span, name.as_str().to_owned()));
        }
    }
    specs.sort_by_key(|(span, _)| *span);
    specs.into_iter().map(|(_, spec)| spec).collect()
}
