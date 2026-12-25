use anyhow::{Context, Result, ensure};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub struct PathWatcher {
    watcher: RecommendedWatcher,
    targets: Arc<Mutex<Vec<PathBuf>>>,
    watched: Vec<PathBuf>,
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let simplified = dunce::simplified(path);
    #[cfg(windows)]
    if let Some(text) = simplified.to_str()
        && text
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        return PathBuf::from(format!(r"\\{}", &text[8..]));
    }
    simplified.to_owned()
}

pub(crate) fn paths_equal(left: &Path, right: &Path) -> bool {
    let left = normalize_path(left);
    let right = normalize_path(right);
    #[cfg(windows)]
    {
        let mut left_parts = left.components();
        let mut right_parts = right.components();
        loop {
            match (left_parts.next(), right_parts.next()) {
                (None, None) => return true,
                (Some(left), Some(right))
                    if left.as_os_str().to_string_lossy().to_lowercase()
                        == right.as_os_str().to_string_lossy().to_lowercase() => {}
                _ => return false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        left == right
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

fn affects_path(path: &Path, event: &Event) -> bool {
    if event.need_rescan() {
        return true;
    }
    // Writing a sibling may update a parent directory's modification time.
    // Only a structural change to an ancestor can replace the watched path.
    let structural = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    !event.kind.is_access()
        && event.paths.iter().any(|changed| {
            paths_equal(changed, path) || (structural && path_starts_with(path, changed))
        })
}

fn same_watch_targets(left: &[PathBuf], right: &[PathBuf]) -> bool {
    left.iter()
        .all(|path| right.iter().any(|other| paths_equal(path, other)))
        && right
            .iter()
            .all(|path| left.iter().any(|other| paths_equal(path, other)))
}

fn watch_targets(path: &Path) -> Vec<&Path> {
    let mut dirs: Vec<_> = path
        .parent()
        .into_iter()
        .flat_map(Path::ancestors)
        .collect();
    // Start with the outermost existing ancestor, including on first run.
    dirs.reverse();
    dirs
}

impl PathWatcher {
    #[cfg(test)]
    pub fn file(path: &Path, changed: impl Fn() + Send + 'static) -> Result<Self> {
        Self::files([path.to_path_buf()], changed)
    }

    pub fn files(
        paths: impl IntoIterator<Item = PathBuf>,
        changed: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let normalized: Vec<PathBuf> = paths
            .into_iter()
            .map(|path| {
                std::path::absolute(path)
                    .map(|path| normalize_path(&path))
                    .map_err(Into::into)
            })
            .collect::<Result<_>>()?;
        let targets = Arc::new(Mutex::new(normalized));
        let watched_targets = Arc::clone(&targets);
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let affected = event.as_ref().map_or(true, |event| {
                let targets = watched_targets
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                targets.iter().any(|path| affects_path(path, event))
            });
            if affected {
                changed();
            }
        })?;
        let mut result = Self {
            watcher,
            targets,
            watched: Vec::new(),
        };
        result.refresh()?;
        Ok(result)
    }

    pub fn set_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Result<bool> {
        let normalized: Vec<PathBuf> = paths
            .into_iter()
            .map(|path| {
                std::path::absolute(path)
                    .map(|path| normalize_path(&path))
                    .map_err(Into::into)
            })
            .collect::<Result<_>>()?;
        {
            let mut targets = self
                .targets
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if same_watch_targets(&targets, &normalized) {
                return Ok(false);
            }
            *targets = normalized;
        }
        self.refresh()?;
        Ok(true)
    }

    /// Rearm before reading. Ancestors also catch replacement when the settings
    /// directory disappears and is recreated.
    pub fn refresh(&mut self) -> Result<()> {
        for path in self.watched.drain(..) {
            let _ = self.watcher.unwatch(&path);
        }
        let targets = self
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        for target in &targets {
            for dir in watch_targets(target) {
                if dir.is_dir() && !self.watched.iter().any(|watched| paths_equal(watched, dir)) {
                    self.watcher
                        .watch(dir, RecursiveMode::NonRecursive)
                        .with_context(|| format!("watch {}", dir.display()))?;
                    self.watched.push(dir.to_owned());
                }
            }
        }
        ensure!(!self.watched.is_empty(), "no existing directory to watch");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::mpsc, time::Duration};

    #[test]
    fn ancestor_metadata_updates_do_not_reload_the_profile() {
        let parent = Path::new("settings");
        let profile = parent.join("laztty.ts");
        let modified = Event::new(EventKind::Modify(ModifyKind::Any));
        assert!(!affects_path(
            &profile,
            &modified.clone().add_path(parent.into())
        ));
        assert!(affects_path(&profile, &modified.add_path(profile.clone())));
        let removed = Event::new(EventKind::Remove(notify::event::RemoveKind::Folder));
        assert!(affects_path(&profile, &removed.add_path(parent.into())));
    }

    #[test]
    fn config_registers_ancestors_from_outermost_to_innermost() {
        let root = Path::new("settings");
        let dir = root.join("profile");
        assert_eq!(
            watch_targets(&dir.join("laztty.ts")),
            [Path::new(""), root, &dir]
        );
    }

    #[test]
    fn rescan_always_reloads_the_config() {
        let event = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(affects_path(Path::new("laztty.ts"), &event));
    }

    fn changed(rx: &mpsc::Receiver<()>, watcher: &mut PathWatcher) {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("config notification");
        watcher.refresh().unwrap();
        // Drain one save's multiple notifications as the host's debounce does.
        while rx.recv_timeout(Duration::from_millis(75)).is_ok() {
            watcher.refresh().unwrap();
        }
    }

    #[test]
    fn detects_saves_atomic_replacement_and_recreated_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("settings").join("nested");
        let config = parent.join("laztty.ts");
        let (tx, rx) = mpsc::channel();
        let mut watcher = PathWatcher::file(&config, move || {
            let _ = tx.send(());
        })
        .unwrap();

        fs::create_dir_all(&parent).unwrap();
        fs::write(&config, "first").unwrap();
        changed(&rx, &mut watcher);
        assert_eq!(fs::read_to_string(&config).unwrap(), "first");

        fs::write(&config, "saved").unwrap();
        changed(&rx, &mut watcher);
        let replacement = parent.join("replacement.ts");
        fs::write(&replacement, "replaced").unwrap();
        fs::rename(&replacement, &config).unwrap();
        changed(&rx, &mut watcher);
        assert_eq!(fs::read_to_string(&config).unwrap(), "replaced");

        // Replace an ancestor and the target before processing notifications.
        fs::remove_dir_all(temp.path().join("settings")).unwrap();
        fs::create_dir_all(&parent).unwrap();
        fs::write(&config, "recreated").unwrap();
        changed(&rx, &mut watcher);
        fs::write(&config, "saved again").unwrap();
        changed(&rx, &mut watcher);
        assert_eq!(fs::read_to_string(&config).unwrap(), "saved again");

        // A reload can run while the config directory is still absent.
        fs::remove_dir_all(&parent).unwrap();
        changed(&rx, &mut watcher);
        fs::create_dir(&parent).unwrap();
        fs::write(&config, "back after reload").unwrap();
        changed(&rx, &mut watcher);
        fs::write(&config, "final save").unwrap();
        changed(&rx, &mut watcher);
        fs::write(parent.join("unrelated.ts"), "unrelated").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_comparisons_ignore_case_for_targets_and_ancestors() {
        let target = Path::new(r"C:\Settings\Laztty\Colors.ts");
        let modified = Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(PathBuf::from(r"c:\settings\laztty\colors.ts"));
        assert!(affects_path(target, &modified));
        let ancestor = Event::new(EventKind::Create(notify::event::CreateKind::Folder))
            .add_path(PathBuf::from(r"C:\SETTINGS\laztty"));
        assert!(affects_path(target, &ancestor));
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_canonical_paths_match_normal_events_and_unc() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("laztty.ts");
        fs::write(&file, "").unwrap();
        let verbatim = fs::canonicalize(&file).unwrap();
        assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
        let normal = dunce::canonicalize(&file).unwrap();
        let event = Event::new(EventKind::Modify(ModifyKind::Any)).add_path(normal.clone());
        assert!(affects_path(&verbatim, &event));
        let event = Event::new(EventKind::Modify(ModifyKind::Any)).add_path(verbatim.clone());
        assert!(affects_path(&normal, &event));

        let unc = Path::new(r"\\server\share\laztty.ts");
        let unc_verbatim = Path::new(r"\\?\UNC\server\share\laztty.ts");
        assert!(paths_equal(unc, unc_verbatim));
        assert!(path_starts_with(unc_verbatim, Path::new(r"\\server\share")));
        let event = Event::new(EventKind::Modify(ModifyKind::Any)).add_path(unc.to_path_buf());
        assert!(affects_path(unc_verbatim, &event));
    }

    #[test]
    fn watches_a_missing_import_candidate_created_later() {
        let temp = tempfile::tempdir().unwrap();
        let entry = temp.path().join("laztty.ts");
        fs::write(&entry, "first").unwrap();
        let missing = temp.path().join("parts").join("colors.ts");
        let (tx, rx) = mpsc::channel();
        let mut watcher = PathWatcher::files([entry, missing.clone()], move || {
            let _ = tx.send(());
        })
        .unwrap();
        fs::create_dir_all(missing.parent().unwrap()).unwrap();
        fs::write(&missing, "color").unwrap();
        changed(&rx, &mut watcher);
        assert_eq!(fs::read_to_string(&missing).unwrap(), "color");
    }

    #[test]
    fn watches_imported_files_added_after_start() {
        let temp = tempfile::tempdir().unwrap();
        let entry = temp.path().join("laztty.ts");
        let imported = temp.path().join("colors.ts");
        fs::write(&entry, "first").unwrap();
        fs::write(&imported, "color").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut watcher = PathWatcher::file(&entry, move || {
            let _ = tx.send(());
        })
        .unwrap();
        watcher
            .set_paths([entry.clone(), imported.clone()])
            .unwrap();
        fs::write(&imported, "changed").unwrap();
        changed(&rx, &mut watcher);
        assert_eq!(fs::read_to_string(&imported).unwrap(), "changed");
    }
}
