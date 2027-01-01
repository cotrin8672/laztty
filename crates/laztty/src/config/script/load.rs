use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, anyhow};
use oxc_allocator::Allocator;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;
use oxc_syntax::module_record::{ModuleRecord, RequestedModule};
use rune_psychoscript::Sources;

use super::{MAX_FILE_BYTES, MAX_FILES};
use crate::watch::normalize_path;

mod bun;
#[cfg(test)]
mod tests;

pub(super) type LoadedSources = (Sources, crate::config::ConfigFiles);

#[cfg(test)]
pub(super) fn load_sources(path: &Path, source: &str) -> Result<LoadedSources> {
    let scan = scan(path, source);
    if let Some(error) = scan.error {
        return Err(error);
    }
    Ok((scan.sources, scan.files))
}

pub(super) fn load_sources_with_watch(
    path: &Path,
    source: &str,
) -> (Result<LoadedSources>, Vec<PathBuf>) {
    let scan = scan(path, source);
    let watch = scan.watch;
    let result = match scan.error {
        Some(error) => Err(error),
        None => Ok((scan.sources, scan.files)),
    };
    (result, watch)
}

#[cfg(test)]
pub(crate) fn recovery_watch_paths(path: &Path, source: &str) -> Vec<PathBuf> {
    scan(path, source).watch
}

pub(crate) fn entry_watch_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .map(|path| normalize_path(&path))
        .unwrap_or_else(|_| normalize_path(path))
}

struct Scan {
    sources: Sources,
    files: crate::config::ConfigFiles,
    watch: Vec<PathBuf>,
    error: Option<anyhow::Error>,
}

fn record_error(slot: &mut Option<anyhow::Error>, error: anyhow::Error) {
    if slot.is_none() {
        *slot = Some(error);
    }
}

struct ScanState<'a> {
    folder: &'a Path,
    roots: Vec<PathBuf>,
    watch: Vec<PathBuf>,
    watch_seen: HashSet<String>,
    sources: Sources,
    files: crate::config::ConfigFiles,
    seen: HashMap<String, String>,
    imported_names: HashMap<String, (String, String)>,
    queue: Vec<(String, String)>,
    packages: Vec<String>,
    error: Option<anyhow::Error>,
}

impl<'a> ScanState<'a> {
    fn new(folder: &'a Path, roots: Vec<PathBuf>, entry_path: PathBuf) -> Self {
        let mut state = Self {
            folder,
            roots,
            watch: Vec::new(),
            watch_seen: HashSet::new(),
            sources: Sources::new(),
            files: Vec::new(),
            seen: HashMap::new(),
            imported_names: HashMap::new(),
            queue: Vec::new(),
            packages: Vec::new(),
            error: None,
        };
        state.add_watch(entry_path);
        state
    }

    fn add_watch(&mut self, candidate: PathBuf) {
        let candidate = normalize_path(&candidate);
        if self.watch_seen.insert(path_key(&candidate)) {
            self.watch.push(candidate);
        }
    }

    fn record_error(&mut self, error: anyhow::Error) {
        record_error(&mut self.error, error);
    }

    fn add_missing_watch(&mut self, resolved: &str) {
        for candidate in candidate_paths(resolved) {
            let candidate = self.folder.join(candidate);
            let candidate = std::path::absolute(&candidate).unwrap_or(candidate);
            self.add_watch(candidate);
        }
    }

    fn start_entry(&mut self, entry_name: String, entry_path: PathBuf, source: &str) {
        let module_name = normalize_extension(&entry_name);
        let normalized = normalize_imports(source, &module_name);
        self.sources = Sources::new()
            .with(&module_name, normalized.clone())
            .with(
                "__laztty_defaults.tsx",
                include_str!("../../../../../guide/docs/types/defaults.tsx"),
            )
            .with(
                "__laztty_themes.ts",
                include_str!("../../../../../guide/docs/types/themes.ts"),
            )
            .entry(&module_name);
        let key = path_key(&entry_path);
        self.imported_names
            .insert(key.clone(), (module_name.clone(), module_name.clone()));
        self.files.push((entry_path, source.as_bytes().to_vec()));
        self.seen.insert(key, normalized);
        self.queue.push((module_name, source.to_owned()));
    }

    fn process_import(&mut self, from_file: &str, spec: &str) {
        if spec == "laztty" || spec == "laztty/defaults" || spec == "laztty/themes" {
            return;
        }
        if bun::package(spec) {
            if self.packages.iter().any(|name| name == spec) {
                return;
            }
            if self.packages.len() >= MAX_FILES {
                self.record_error(anyhow!("too many package imports"));
            } else {
                self.packages.push(spec.to_owned());
            }
            return;
        }
        if !(spec.starts_with("./") || spec.starts_with("../")) {
            self.record_error(anyhow!(
                "{from_file}: expected a relative import or an installed npm package: {spec:?}"
            ));
            return;
        }
        if invalid_specifier(spec) {
            self.record_error(anyhow!(
                "{from_file}: import escapes configuration folder: {spec:?}"
            ));
            return;
        }
        let Some(resolved) = resolve_confined(parent_dir(from_file), spec) else {
            self.record_error(anyhow!(
                "{from_file}: import escapes configuration folder: {spec:?}"
            ));
            return;
        };
        let Some(found) = find_file(self.folder, &resolved) else {
            self.record_error(anyhow!("{from_file}: module not found: {spec:?}"));
            self.add_missing_watch(&resolved);
            return;
        };
        self.import_found(from_file, spec, found);
    }

    fn import_found(&mut self, from_file: &str, spec: &str, found: String) {
        let file_path = self.folder.join(&found);
        let real = match dunce::canonicalize(&file_path) {
            Ok(real) => normalize_path(&real),
            Err(cause) => {
                self.record_error(
                    anyhow::Error::new(cause).context(format!("read {}", file_path.display())),
                );
                let candidate =
                    std::path::absolute(&file_path).unwrap_or_else(|_| file_path.clone());
                self.add_watch(candidate);
                return;
            }
        };
        if !self.roots.iter().any(|root| path_starts_with(&real, root)) {
            self.record_error(anyhow!(
                "{from_file}: import escapes configuration folder: {spec:?}"
            ));
            return;
        }
        // Watch the import as written too: replacing a symbolic link changes
        // which file it reads without touching the file read before.
        let written = std::path::absolute(&file_path).unwrap_or_else(|_| file_path.clone());
        // Case-insensitive deduplication keeps the first spelling.
        self.add_watch(real.clone());
        self.add_watch(written);
        let key = path_key(&real);
        if let Some(imported) = self.seen.get(&key).cloned() {
            self.handle_seen(from_file, spec, &found, key, imported);
            return;
        }
        self.load_new_import(spec, found, real, key);
    }

    fn handle_seen(
        &mut self,
        from_file: &str,
        spec: &str,
        found: &str,
        key: String,
        imported: String,
    ) {
        let module_name = normalize_extension(found);
        if let Some((previous, previous_module)) = self.imported_names.get(&key) {
            if previous_module != &module_name
                && previous_module.to_lowercase() == module_name.to_lowercase()
            {
                self.record_error(anyhow!(
                    "{from_file}: import {spec:?} conflicts with {previous:?} for the same file; use one spelling"
                ));
            }
            return;
        }
        self.imported_names
            .insert(key, (spec.to_owned(), module_name.clone()));
        if self.sources.get(&module_name).is_none() {
            self.sources.insert(&module_name, imported);
        }
    }

    fn load_new_import(&mut self, spec: &str, found: String, real: PathBuf, key: String) {
        if self.files.len() >= MAX_FILES {
            self.record_error(anyhow!("configuration imports exceed {MAX_FILES} files"));
            return;
        }
        let file_path = self.folder.join(&found);
        let (bytes, imported) = match read_import_file(&file_path, &real).and_then(|bytes| {
            let source = import_source(&file_path, &bytes)?;
            Ok((bytes, source))
        }) {
            Ok(imported) => imported,
            Err(error) => {
                self.record_error(error);
                return;
            }
        };
        let stripped = imported.trim_start_matches('\u{feff}').to_owned();
        let module_name = normalize_extension(&found);
        if self.sources.get(&module_name).is_some() {
            self.record_error(anyhow!(
                "configuration module name collision: {module_name}"
            ));
            return;
        }
        let normalized = normalize_imports(&stripped, &module_name);
        self.imported_names
            .insert(key.clone(), (spec.to_owned(), module_name.clone()));
        self.seen.insert(key, normalized.clone());
        self.sources.insert(&module_name, normalized);
        self.files.push((real, bytes));
        self.queue.push((module_name, stripped));
    }

    fn into_scan(self) -> Scan {
        Scan {
            sources: self.sources,
            files: self.files,
            watch: self.watch,
            error: self.error,
        }
    }
}

fn scan(path: &Path, source: &str) -> Scan {
    let folder = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let folder_abs = std::path::absolute(folder).unwrap_or_else(|_| folder.to_owned());
    let folder_real = dunce::canonicalize(&folder_abs)
        .map(|path| normalize_path(&path))
        .unwrap_or_else(|_| normalize_path(&folder_abs));
    let entry_path = entry_watch_path(path);
    let mut roots = vec![folder_real];
    if let Some(parent) = entry_path.parent()
        && !roots
            .iter()
            .any(|root| path_starts_with(parent, root) && path_starts_with(root, parent))
    {
        roots.push(parent.to_owned());
    }
    let mut state = ScanState::new(folder, roots, entry_path.clone());
    // The entry may be a symbolic link too; see `import_found`.
    state.add_watch(std::path::absolute(path).unwrap_or_else(|_| path.to_owned()));
    let Some(entry_name) = path.file_name().and_then(|name| name.to_str()) else {
        state.record_error(anyhow!("configuration file name is not valid UTF-8"));
        return state.into_scan();
    };
    if source.len() > MAX_FILE_BYTES {
        state.record_error(anyhow!(
            "configuration file exceeds 1 MiB: {}",
            path.display()
        ));
        return state.into_scan();
    }
    state.start_entry(entry_name.to_owned(), entry_path, source);
    let mut index = 0;
    while index < state.queue.len() {
        let (from_file, text) = state.queue[index].clone();
        index += 1;
        for spec in import_specs(&text, &from_file) {
            state.process_import(&from_file, &spec);
        }
    }
    if state.error.is_none() && !state.packages.is_empty() {
        let specs = std::mem::take(&mut state.packages);
        if let Err(error) = bun::load(&mut state, &specs) {
            state.record_error(error);
        }
    }
    state.into_scan()
}

fn read_error(file_path: &Path, cause: std::io::Error) -> anyhow::Error {
    anyhow::Error::new(cause).context(format!("read {}", file_path.display()))
}

fn read_import_file(file_path: &Path, real: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(real).map_err(|cause| read_error(file_path, cause))?;
    let metadata = file
        .metadata()
        .map_err(|cause| read_error(file_path, cause))?;
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(anyhow!(
            "configuration file exceeds 1 MiB: {}",
            file_path.display()
        ));
    }
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|cause| read_error(file_path, cause))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(anyhow!(
            "configuration file exceeds 1 MiB: {}",
            file_path.display()
        ));
    }
    Ok(bytes)
}

fn import_source(file_path: &Path, bytes: &[u8]) -> Result<String> {
    if let Some(mime) = file_path.to_str().and_then(asset_mime) {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let value = if mime == "image/svg+xml" {
            std::str::from_utf8(bytes)?
                .trim_start_matches('\u{feff}')
                .to_owned()
        } else {
            format!("data:{mime};base64,{}", STANDARD.encode(bytes))
        };
        return Ok(format!(
            "export default {};",
            serde_json::to_string(&value)?
        ));
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|cause| {
            read_error(
                file_path,
                std::io::Error::new(std::io::ErrorKind::InvalidData, cause),
            )
        })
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

fn strip_suffix_ci<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let start = value.len().checked_sub(suffix.len())?;
    let tail = value.get(start..)?;
    tail.eq_ignore_ascii_case(suffix).then(|| &value[..start])
}

fn ends_with_ci(value: &str, suffix: &str) -> bool {
    strip_suffix_ci(value, suffix).is_some()
}

fn asset_mime(path: &str) -> Option<&'static str> {
    [
        (".svg", "image/svg+xml"),
        (".png", "image/png"),
        (".jpg", "image/jpeg"),
        (".jpeg", "image/jpeg"),
        (".webp", "image/webp"),
    ]
    .into_iter()
    .find_map(|(ext, mime)| ends_with_ci(path, ext).then_some(mime))
}

fn is_script_path(path: &str) -> bool {
    [".js", ".jsx", ".tsx", ".json"]
        .iter()
        .any(|suffix| ends_with_ci(path, suffix))
        || (ends_with_ci(path, ".ts") && !ends_with_ci(path, ".d.ts"))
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
    if asset_mime(base).is_some() {
        return vec![base.to_owned()];
    }
    if is_script_path(base) {
        candidates.push(base.to_owned());
    }
    if let Some(stem) = strip_suffix_ci(base, ".js") {
        for ext in [".ts", ".tsx", ".jsx"] {
            candidates.push(format!("{stem}{ext}"));
        }
    } else if let Some(stem) = strip_suffix_ci(base, ".jsx") {
        candidates.push(format!("{stem}.tsx"));
    } else if !(ends_with_ci(base, ".ts")
        || ends_with_ci(base, ".tsx")
        || ends_with_ci(base, ".json"))
    {
        for suffix in SUFFIXES {
            candidates.push(format!("{base}{suffix}"));
        }
    }
    candidates
}

fn find_file(folder: &Path, base: &str) -> Option<String> {
    candidate_paths(base).into_iter().find(|candidate| {
        (asset_mime(candidate).is_some() || is_script_path(candidate))
            && folder.join(candidate).is_file()
    })
}

fn path_key(path: &Path) -> String {
    let path = normalize_path(path);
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
    let path = normalize_path(path);
    let base = normalize_path(base);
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
        path.starts_with(&base)
    }
}

fn normalize_extension(name: &str) -> String {
    if asset_mime(name).is_some() {
        return format!("{name}.ts");
    }
    for suffix in [".tsx", ".jsx", ".json", ".ts", ".js"] {
        if let Some(stem) = strip_suffix_ci(name, suffix) {
            return format!("{stem}{suffix}");
        }
    }
    name.to_owned()
}

fn specifier_content_span(source: &str, start: u32, end: u32) -> Option<(usize, usize)> {
    let start = start as usize;
    let end = end as usize;
    let slice = source.get(start..end)?;
    let quote = slice.as_bytes().first().copied()?;
    if matches!(quote, b'"' | b'\'') && slice.as_bytes().last() == Some(&quote) {
        Some((start + 1, end - 1))
    } else {
        Some((start, end))
    }
}

fn normalize_imports(source: &str, file: &str) -> String {
    if ends_with_ci(file, ".json") {
        return source.to_owned();
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type_for(file))
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            enable_ident_hashes: false,
            ..Default::default()
        })
        .parse();
    if !parsed.diagnostics.is_empty() {
        return source.to_owned();
    }
    let mut edits = Vec::new();
    for (name, occurrences) in parsed.module_record.requested_modules.iter() {
        let normalized = if name.as_str() == "laztty/defaults" {
            "@self/__laztty_defaults".to_owned()
        } else if name.as_str() == "laztty/themes" {
            "@self/__laztty_themes".to_owned()
        } else if bun::package(name.as_str()) {
            format!("@self/{}", bun::module(name.as_str()))
        } else {
            normalize_extension(name.as_str())
        };
        if normalized == name.as_str() {
            continue;
        }
        for occurrence in occurrences.iter() {
            if let Some((start, end)) =
                specifier_content_span(source, occurrence.span.start, occurrence.span.end)
            {
                edits.push((start, end, normalized.clone()));
            }
        }
    }
    if edits.is_empty() {
        return source.to_owned();
    }
    edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut result = source.to_owned();
    for (start, end, replacement) in edits {
        result.replace_range(start..end, &replacement);
    }
    result
}

fn source_type_for(file: &str) -> SourceType {
    if ends_with_ci(file, ".tsx") {
        SourceType::tsx()
    } else if ends_with_ci(file, ".jsx") {
        SourceType::unambiguous().with_jsx(true)
    } else if ends_with_ci(file, ".ts") {
        SourceType::ts()
    } else {
        SourceType::unambiguous()
    }
}

fn entries_are_type_only(flags: impl Iterator<Item = bool>) -> bool {
    let mut matched = false;
    for is_type in flags {
        matched = true;
        if !is_type {
            return false;
        }
    }
    matched
}

fn occurrence_is_type_only(record: &ModuleRecord<'_>, occurrence: &RequestedModule) -> bool {
    if occurrence.is_type {
        return true;
    }
    if occurrence.is_import {
        return entries_are_type_only(
            record
                .import_entries
                .iter()
                .filter(|entry| {
                    entry.statement_span == occurrence.statement_span
                        && entry.module_request.span == occurrence.span
                })
                .map(|entry| entry.is_type),
        );
    }
    entries_are_type_only(
        record
            .local_export_entries
            .iter()
            .chain(record.indirect_export_entries.iter())
            .chain(record.star_export_entries.iter())
            .filter(|entry| {
                entry
                    .module_request
                    .as_ref()
                    .is_some_and(|request| request.span == occurrence.span)
            })
            .map(|entry| entry.is_type),
    )
}

fn requested_spec(
    record: &ModuleRecord<'_>,
    name: &str,
    occurrences: &[RequestedModule],
) -> Option<(u32, String)> {
    let first_span = occurrences
        .iter()
        .map(|occurrence| occurrence.span.start)
        .min()?;
    let has_value = occurrences
        .iter()
        .any(|occurrence| !occurrence_is_type_only(record, occurrence));
    has_value.then(|| (first_span, name.to_owned()))
}

fn import_specs(source: &str, file: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type_for(file))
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
    let mut specs: Vec<(u32, String)> = record
        .requested_modules
        .iter()
        .filter_map(|(name, occurrences)| requested_spec(record, name.as_str(), occurrences))
        .collect();
    specs.sort_by_key(|(span, _)| *span);
    specs.into_iter().map(|(_, spec)| spec).collect()
}
