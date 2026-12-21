//! Keep the ownership record outside WebView2's data tree. A locked
//! descriptor protects a live attachment, even when no controllers are open.
use anyhow::{Context, Result, ensure};
use laztty_win_ipc::process::{ProcessState, poll_exit};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::ERROR_INVALID_PARAMETER, Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
};

const PREFIX: &str = "attach-";
const MARKER: &str = "laztty-offline-webview2-v1";
pub(super) struct Profile {
    pub(super) path: PathBuf,
    lease: File,
}

impl Profile {
    pub(super) fn create() -> Result<Self> {
        let root = crate::app_dir::local()?.join("offline-webviews");
        fs::create_dir_all(&root)?;
        check_root(&root)?;
        let scan = root.clone();
        std::thread::Builder::new()
            .name("offline-webview-recovery".into())
            .spawn(move || recover(&scan))?;
        Self::allocate(&root)
    }

    fn allocate(root: &Path) -> Result<Self> {
        check_root(root)?;
        let dir = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(24)
            .tempdir_in(root)?;
        let path = dir.path().join("profile");
        fs::create_dir(&path)?;
        let mut lease = File::create_new(dir.path().join("owner"))?;
        lease.try_lock()?;
        writeln!(
            lease,
            "{MARKER} {}",
            dir.path().file_name().unwrap().to_string_lossy()
        )?;
        lease.sync_all()?;
        let _ = dir.keep();
        Ok(Self { path, lease })
    }

    pub(super) fn record(&self, pid: u32) -> io::Result<()> {
        writeln!(&self.lease, "{pid}")?;
        self.lease.sync_data()
    }

    pub(super) fn matches(&self, actual: &str) -> bool {
        let Ok(path) = self.path.canonicalize() else {
            return false;
        };
        self.path.parent().is_some_and(|dir| plain(dir).is_ok())
            && plain(&self.path).is_ok()
            && Path::new(actual)
                .canonicalize()
                .is_ok_and(|other| other == path)
    }

    pub(super) fn cleanup(self) {
        for attempt in 0..4 {
            if attempt != 0 {
                std::thread::sleep(Duration::from_millis(40 << attempt));
            }
            match self.remove_data() {
                Ok(()) => {
                    let dir = self.path.parent().unwrap();
                    drop(self.lease);
                    if let Err(error) =
                        fs::remove_file(dir.join("owner")).and_then(|_| fs::remove_dir(dir))
                    {
                        tracing::warn!("Offline WebView2 ownership record cleanup: {error}");
                    }
                    return;
                }
                Err(error) => tracing::warn!(
                    "Offline WebView2 cleanup deferred at {} (attempt {}): {error}",
                    self.path.display(),
                    attempt + 1
                ),
            }
        }
    }

    fn remove_data(&self) -> Result<()> {
        let dir = self
            .path
            .parent()
            .context("missing offline profile parent")?;
        check_root(dir.parent().context("missing offline profile root")?)?;
        plain(dir)?;
        plain(&dir.join("owner"))?;
        if self.path.try_exists()? {
            check_unused_tree(&self.path)?;
            // Only a verified profile subdirectory is ever removed recursively.
            fs::remove_dir_all(&self.path)?;
        }
        Ok(())
    }
}

fn check_root(root: &Path) -> Result<()> {
    ensure!(root.is_absolute(), "offline profile root must be absolute");
    for component in root.ancestors() {
        plain(component)?;
    }
    Ok(())
}

fn plain(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "reparse point at {}",
        path.display()
    );
    Ok(metadata)
}

fn check_unused_tree(path: &Path) -> Result<()> {
    let mut remaining = vec![path.to_owned()];
    while let Some(path) = remaining.pop() {
        let metadata = plain(&path)?;
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                remaining.push(entry?.path());
            }
        } else {
            OpenOptions::new().read(true).share_mode(0).open(path)?;
        }
    }
    Ok(())
}

fn recover(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name
            .strip_prefix(PREFIX)
            .is_some_and(|id| id.len() == 24 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            continue;
        }
        match recover_profile(root, name) {
            Ok(profile) => profile.cleanup(),
            Err(error) => tracing::debug!("retain Offline WebView2 folder {name}: {error}"),
        }
    }
}

fn recover_profile(root: &Path, name: &str) -> Result<Profile> {
    check_root(root)?;
    let dir = root.join(name);
    plain(&dir)?;
    let owner = dir.join("owner");
    let metadata = plain(&owner)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 65536,
        "invalid offline profile owner"
    );
    let mut lease = OpenOptions::new().read(true).write(true).open(owner)?;
    lease.try_lock()?;
    let mut record = String::new();
    lease.read_to_string(&mut record)?;
    let mut lines = record.lines();
    ensure!(
        record.ends_with('\n') && lines.next() == Some(&format!("{MARKER} {name}")),
        "unrecognized offline profile"
    );
    for pid in lines {
        ensure!(exited(pid.parse()?)?, "WebView2 is still running");
    }
    Ok(Profile {
        path: dir.join("profile"),
        lease,
    })
}

fn exited(pid: u32) -> io::Result<bool> {
    // A reused PID or a failed wait is treated as busy.
    match poll_exit(pid) {
        Ok(state) => Ok(matches!(state, ProcessState::Exited)),
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A subprocess exercises the actual profile entry without changing the
    // environment of parallel tests. The ordinary WebView children keep their ACLs.
    #[test]
    fn profile_first_creates_a_user_owned_application_parent() -> Result<()> {
        use laztty_win_ipc::security::{current_user_sid, test_support::directory_owner_sid};
        const CHILD: &str = "LAZTTY_TEST_PROFILE_FIRST";
        if let Some(base) = std::env::var_os(CHILD) {
            let base = PathBuf::from(base);
            assert_eq!(
                std::env::var_os("LOCALAPPDATA").as_deref(),
                Some(base.as_os_str())
            );
            let profile = Profile::create()?;
            assert!(
                profile
                    .path
                    .starts_with(base.join("laztty/offline-webviews"))
            );
            assert_eq!(
                directory_owner_sid(&base.join("laztty"))?,
                current_user_sid()?
            );
            profile.cleanup();
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "webview::offline::profile::tests::profile_first_creates_a_user_owned_application_parent", "--nocapture"])
            .env(CHILD, temp.path())
            .env("LOCALAPPDATA", temp.path())
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            directory_owner_sid(&temp.path().join("laztty"))?,
            current_user_sid()?
        );
        Ok(())
    }

    #[test]
    fn a_locked_file_defers_the_entire_cleanup_until_release() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Profile::allocate(root.path())?;
        let path = profile.path.clone();
        let data = path.join("locked");
        fs::write(&data, "busy")?;
        fs::write(path.join("other"), "untouched")?;
        let lock = File::open(&data)?;
        assert!(profile.remove_data().is_err());
        assert!(path.join("other").is_file());
        drop(lock);
        profile.cleanup();
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn recovery_removes_the_profile_of_an_exited_worker() -> Result<()> {
        use std::process::{Command, Stdio};

        let root = tempfile::tempdir()?;
        let profile = Profile::allocate(root.path())?;
        let path = profile.path.clone();
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()?;
        profile.record(child.id())?;
        assert!(child.wait()?.success());
        // Keep the child handle while checking to prevent reuse of its PID.
        drop(profile);
        recover(root.path());
        assert!(!path.exists());
        drop(child);
        Ok(())
    }

    #[test]
    fn recovery_respects_owner_locks_processes_and_unrecognized_directories() -> Result<()> {
        let root = tempfile::tempdir()?;
        let first = Profile::allocate(root.path())?;
        let second = Profile::allocate(root.path())?;
        assert_ne!(first.path, second.path);
        assert!(first.matches(first.path.to_str().unwrap()));
        assert!(!first.matches(second.path.to_str().unwrap()));
        let path = first.path.clone();
        let active = second.path.clone();
        second.record(std::process::id())?;
        drop(second);
        let unknown = root.path().join(format!("{PREFIX}{}", "a".repeat(24)));
        fs::create_dir(&unknown)?;
        fs::write(unknown.join("owner"), "unknown")?;
        recover(root.path());
        assert!(path.exists());
        drop(first);
        recover(root.path());
        assert!(!path.exists());
        assert!(active.exists());
        assert!(unknown.join("owner").exists());
        Ok(())
    }
}
