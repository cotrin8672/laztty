use anyhow::{Context, Result, ensure};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    File,
    Tree,
}

pub struct PathWatcher {
    watcher: RecommendedWatcher,
    path: PathBuf,
    scope: Scope,
    watched: Vec<PathBuf>,
}

fn affects_path(path: &Path, scope: Scope, event: &Event) -> bool {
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
            changed == path
                || (structural && path.starts_with(changed))
                || (scope == Scope::Tree && changed.starts_with(path))
        })
}

fn watch_targets(path: &Path, scope: Scope) -> impl Iterator<Item = (&Path, RecursiveMode)> {
    let start = match scope {
        Scope::File => path.parent(),
        Scope::Tree => Some(path),
    };
    let mut directories: Vec<_> = start.into_iter().flat_map(Path::ancestors).collect();
    if scope == Scope::File {
        // Start with the outermost existing ancestor for a configuration file.
        directories.sort_unstable();
    }
    directories.into_iter().map(move |dir| {
        let mode = if scope == Scope::Tree && dir == path {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        (dir, mode)
    })
}

impl PathWatcher {
    pub fn file(path: &Path, changed: impl Fn() + Send + 'static) -> Result<Self> {
        Self::new(std::path::absolute(path)?, Scope::File, changed)
    }

    pub fn web_assets(entry: &Path, changed: impl Fn() + Send + 'static) -> Result<Self> {
        let root = entry
            .parent()
            .context("HTML entry has no parent directory")?;
        Self::new(root.to_owned(), Scope::Tree, changed)
    }

    fn new(path: PathBuf, scope: Scope, changed: impl Fn() + Send + 'static) -> Result<Self> {
        let watched_path = path.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            if event
                .as_ref()
                .map_or(true, |event| affects_path(&watched_path, scope, event))
            {
                changed();
            }
        })?;
        let mut result = Self {
            watcher,
            path,
            scope,
            watched: Vec::new(),
        };
        result.refresh()?;
        Ok(result)
    }

    /// Rearm before reading. Ancestors also catch replacement when a settings
    /// directory or a web build output disappears and is recreated.
    pub fn refresh(&mut self) -> Result<()> {
        for path in self.watched.drain(..) {
            let _ = self.watcher.unwatch(&path);
        }
        for (dir, mode) in watch_targets(&self.path, self.scope) {
            if dir.is_dir() {
                self.watcher
                    .watch(dir, mode)
                    .with_context(|| format!("watch {}", dir.display()))?;
                self.watched.push(dir.to_owned());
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
        let profile = parent.join("laztty.lua");
        let modified = Event::new(EventKind::Modify(ModifyKind::Any));
        assert!(!affects_path(
            &profile,
            Scope::File,
            &modified.clone().add_path(parent.into())
        ));
        assert!(affects_path(
            &profile,
            Scope::File,
            &modified.add_path(profile.clone())
        ));
        let removed = Event::new(EventKind::Remove(notify::event::RemoveKind::Folder));
        assert!(affects_path(
            &profile,
            Scope::File,
            &removed.add_path(parent.into())
        ));
    }

    #[test]
    fn file_and_tree_register_the_same_ancestors_in_their_original_order() {
        use RecursiveMode::{NonRecursive, Recursive};
        let parent = Path::new("settings");
        let root = parent.join("site");
        let entry = root.join("index.html");
        assert_eq!(
            watch_targets(&entry, Scope::File).collect::<Vec<_>>(),
            [
                (Path::new(""), NonRecursive),
                (parent, NonRecursive),
                (root.as_path(), NonRecursive),
            ]
        );
        assert_eq!(
            watch_targets(&root, Scope::Tree).collect::<Vec<_>>(),
            [
                (root.as_path(), Recursive),
                (parent, NonRecursive),
                (Path::new(""), NonRecursive),
            ]
        );
    }

    #[test]
    fn tree_filters_descendants_and_both_scopes_honor_rescan() {
        use notify::event::{AccessKind, Flag};
        let root = Path::new("build");
        let asset = root.join("site").join("main.js");
        let changed = Event::new(EventKind::Modify(ModifyKind::Any)).add_path(asset.clone());
        assert!(!affects_path(root, Scope::File, &changed));
        assert!(affects_path(root, Scope::Tree, &changed));
        let access = Event::new(EventKind::Access(AccessKind::Any)).add_path(asset);
        assert!(!affects_path(root, Scope::Tree, &access));
        let rescan = access.set_flag(Flag::Rescan);
        assert!(affects_path(root, Scope::File, &rescan));
        assert!(affects_path(root, Scope::Tree, &rescan));
    }

    #[test]
    fn detects_built_assets_below_the_entry_but_ignores_sibling_source() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("dist");
        let assets = output.join("assets");
        fs::create_dir_all(&assets).unwrap();
        let (tx, rx) = mpsc::channel();
        let _watcher = PathWatcher::web_assets(&output.join("index.html"), move || {
            let _ = tx.send(());
        })
        .unwrap();

        fs::write(temp.path().join("src.ts"), "change source only").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        fs::write(assets.join("index.js"), "change built asset").unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("built asset change");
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
        let config = parent.join("laztty.lua");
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
        let replacement = parent.join("replacement.lua");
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
}
