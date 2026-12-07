use crate::config::ConfigModule;
use anyhow::{Context, Result, ensure};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub struct ConfigWatcher {
    watcher: RecommendedWatcher,
    entry: PathBuf,
    paths: Arc<Mutex<Vec<PathBuf>>>,
    watched: Vec<PathBuf>,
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
        && event
            .paths
            .iter()
            .any(|changed| changed == path || (structural && path.starts_with(changed)))
}

impl ConfigWatcher {
    pub fn new(
        path: &Path,
        modules: &[ConfigModule],
        changed: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let entry = std::path::absolute(path)?;
        let paths = Arc::new(Mutex::new(vec![entry.clone()]));
        let watched_paths = paths.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.as_ref().map_or(true, |event| {
                watched_paths
                    .lock()
                    .expect("watched paths")
                    .iter()
                    .any(|path| affects_path(path, event))
            }) {
                changed();
            }
        })?;
        let mut result = Self {
            watcher,
            entry,
            paths,
            watched: Vec::new(),
        };
        result.refresh(modules)?;
        Ok(result)
    }
    /// Rearm before reading, including the first read after registration.
    /// Ancestor watches detect replacement of the config directory even when
    /// deletion and recreation occur at the same pathname between notifications.
    pub fn refresh(&mut self, modules: &[ConfigModule]) -> Result<()> {
        let paths: Vec<_> = std::iter::once(self.entry.clone())
            .chain(modules.iter().map(|module| module.path.clone()))
            .collect();
        let directories = paths
            .iter()
            .filter_map(|path| path.parent())
            .flat_map(Path::ancestors)
            .map(Path::to_owned)
            .collect::<BTreeSet<_>>();
        *self.paths.lock().expect("watched paths") = paths;
        watch_directories(
            &mut self.watcher,
            &mut self.watched,
            directories
                .iter()
                .map(|dir| (dir.as_path(), RecursiveMode::NonRecursive)),
        )
    }
}

pub struct WebAssetsWatcher {
    watcher: RecommendedWatcher,
    root: PathBuf,
    watched: Vec<PathBuf>,
}

impl WebAssetsWatcher {
    pub fn new(entry: &Path, changed: impl Fn() + Send + 'static) -> Result<Self> {
        let root = entry
            .parent()
            .context("HTML entry has no parent directory")?
            .to_owned();
        let watched_root = root.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            if event.as_ref().map_or(true, |event| {
                affects_path(&watched_root, event)
                    || (!event.kind.is_access()
                        && event
                            .paths
                            .iter()
                            .any(|path| path.starts_with(&watched_root)))
            }) {
                changed();
            }
        })?;
        let mut result = Self {
            watcher,
            root,
            watched: Vec::new(),
        };
        result.refresh()?;
        Ok(result)
    }

    pub fn refresh(&mut self) -> Result<()> {
        let root = self.root.as_path();
        // The root may be removed or recreated by a build. Watch its ancestors
        // for replacement and its contents for edits to built assets.
        watch_directories(
            &mut self.watcher,
            &mut self.watched,
            root.ancestors().map(|dir| {
                let mode = if dir == root {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                (dir, mode)
            }),
        )
    }
}

fn watch_directories<'a>(
    watcher: &mut RecommendedWatcher,
    watched: &mut Vec<PathBuf>,
    directories: impl IntoIterator<Item = (&'a Path, RecursiveMode)>,
) -> Result<()> {
    for path in watched.drain(..) {
        let _ = watcher.unwatch(&path);
    }
    for (dir, mode) in directories {
        if dir.is_dir() {
            watcher
                .watch(dir, mode)
                .with_context(|| format!("watch {}", dir.display()))?;
            watched.push(dir.to_owned());
        }
    }
    ensure!(!watched.is_empty(), "no existing directory to watch");
    Ok(())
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
    fn detects_built_assets_below_the_entry_but_ignores_sibling_source() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("dist");
        let assets = output.join("assets");
        fs::create_dir_all(&assets).unwrap();
        let (tx, rx) = mpsc::channel();
        let _watcher = WebAssetsWatcher::new(&output.join("index.html"), move || {
            let _ = tx.send(());
        })
        .unwrap();

        fs::write(temp.path().join("src.ts"), "change source only").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        fs::write(assets.join("index.js"), "change built asset").unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("built asset change");
    }

    fn changed(rx: &mpsc::Receiver<()>, watcher: &mut ConfigWatcher) {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("config notification");
        watcher.refresh(&[]).unwrap();
        // Drain one save's multiple notifications as the host's debounce does.
        while rx.recv_timeout(Duration::from_millis(75)).is_ok() {
            watcher.refresh(&[]).unwrap();
        }
    }

    #[test]
    fn detects_saves_atomic_replacement_and_recreated_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("settings").join("nested");
        let config = parent.join("laztty.ts");
        let (tx, rx) = mpsc::channel();
        let mut watcher = ConfigWatcher::new(&config, &[], move || {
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

    #[test]
    fn detects_saves_of_imported_modules() {
        let temp = tempfile::tempdir().unwrap();
        let helpers = temp.path().join("helpers");
        fs::create_dir(&helpers).unwrap();
        let modules = [ConfigModule {
            path: helpers.join("size.ts"),
            source: "export const size = 11;".into(),
        }];
        fs::write(&modules[0].path, &modules[0].source).unwrap();
        let (tx, rx) = mpsc::channel();
        let _watcher = ConfigWatcher::new(&temp.path().join("laztty.ts"), &modules, move || {
            let _ = tx.send(());
        })
        .unwrap();

        fs::write(&modules[0].path, "export const size = 12;").unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("import module notification");
    }
}
