use super::{DLL, HOST, Path, Result, directories, ensure, files, known, pin_file};
use anyhow::Context;
use laztty_win_ipc::{
    package::sha256,
    security::{create_private_file, ensure_private_directory, verify_private_file},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek},
    path::PathBuf,
    sync::OnceLock,
};

const EMBEDDED: &str = include_str!(concat!(env!("OUT_DIR"), "/cef.json"));
type Inventory = BTreeMap<String, String>;

fn inventory(json: &str) -> Result<Inventory> {
    let entries: Inventory = serde_json::from_str(json)?;
    ensure!(
        [HOST, DLL, "libcef.dll"]
            .iter()
            .all(|name| entries.contains_key(*name))
            && entries.keys().all(|n| known(n))
            && serde_json::to_string(&entries)? == json,
        "invalid embedded CEF inventory"
    );
    Ok(entries)
}

struct Verified {
    root: PathBuf,
    _directories: [File; 2],
    pinned: BTreeMap<String, File>,
}

impl Verified {
    fn open(root: PathBuf, mut expected: Inventory) -> Result<Self> {
        let _directories = directories(&root)?;
        let verify = |name: &str, digest: &str| -> Result<File> {
            let mut file =
                pin_file(&root.join(name)).with_context(|| format!("open CEF {name}"))?;
            ensure!(sha256(&file)? == digest, "CEF digest mismatch for {name}");
            file.rewind()?;
            Ok(file)
        };
        // libcef.dll accounts for more than half the bytes. Verify it while
        // the broker pins and checks the smaller DLLs and locale packs.
        let digest = expected
            .remove("libcef.dll")
            .context("missing libcef.dll")?;
        let pinned = std::thread::scope(|scope| -> Result<_> {
            let library = std::thread::Builder::new()
                .spawn_scoped(scope, || verify("libcef.dll", &digest))?;
            let mut pinned = BTreeMap::new();
            for (name, digest) in expected {
                let file = verify(&name, &digest)?;
                pinned.insert(name, file);
            }
            let file = library
                .join()
                .map_err(|_| anyhow::anyhow!("CEF verification worker panicked"))??;
            pinned.insert("libcef.dll".into(), file);
            Ok(pinned)
        })?;
        let verified = Self {
            root,
            _directories,
            pinned,
        };
        verified.check_members()?;
        Ok(verified)
    }

    fn check_members(&self) -> Result<()> {
        let actual = files(&self.root)?;
        ensure!(
            actual.len() == self.pinned.len() && actual.iter().all(|n| self.pinned.contains_key(n)),
            "unexpected CEF runtime contents"
        );
        Ok(())
    }
}

pub(crate) fn executable(root: PathBuf) -> Result<PathBuf> {
    // Only an unpackaged, combined developer build can use an unpinned sidecar.
    if EMBEDDED.is_empty() {
        ensure!(!super::super::build::SPLIT, "split GUI lacks CEF inventory");
        return Ok(root.join(HOST));
    }
    // Retain the verified files, denying writes and replacement through CEF
    // startup, delayed DLL loads and renderer subprocess restarts.
    static HELD: OnceLock<Verified> = OnceLock::new();
    if HELD.get().is_none() {
        let _ = HELD.set(Verified::open(root.clone(), inventory(EMBEDDED)?)?);
    }
    let verified = HELD.get().context("CEF runtime unavailable")?;
    ensure!(verified.root == root, "CEF directory changed");
    verified.check_members()?;
    Ok(root.join(HOST))
}

pub(crate) fn stage(installed: &Path, staged: &Path) -> Result<()> {
    // A combined daily build can embed an inventory for its own browser, but
    // it never publishes a split generation. Its signed v1 test fixtures are
    // independent of any CEF bundle used to build the test executable.
    if !super::super::build::SPLIT || EMBEDDED.is_empty() {
        return Ok(());
    }
    copy_files(
        installed.join("cef"),
        &staged.join("cef"),
        inventory(EMBEDDED)?,
    )
}

fn copy_files(source: PathBuf, target: &Path, expected: Inventory) -> Result<()> {
    // The registry lock excludes other publishers. The split manifest is
    // published last; no published generation may ever be repaired here.
    ensure!(
        !target
            .parent()
            .context("missing generation")?
            .join(laztty_win_ipc::package::MANIFEST)
            .try_exists()?,
        "generation already published"
    );
    let input = Verified::open(source, expected.clone())?;
    ensure_private_directory(target)?;
    ensure_private_directory(&target.join("locales"))?;
    let _guards = directories(target)?;
    ensure!(
        files(target)?
            .iter()
            .all(|name| expected.contains_key(name)),
        "extra retained CEF files"
    );
    // Overlap the independent writes and flushes of the locale packs without
    // scheduling one thread per file or giving up durability before publication.
    const WORKERS: usize = 4;
    std::thread::scope(|scope| -> Result<()> {
        let mut writers = Vec::new();
        for index in 0..WORKERS {
            let files = input.pinned.iter().skip(index).step_by(WORKERS);
            let expected = &expected;
            writers.push(std::thread::Builder::new().spawn_scoped(
                scope,
                move || -> Result<()> {
                    for (name, file) in files {
                        copy_one(file, &target.join(name), &expected[name])
                            .with_context(|| format!("retain CEF file {name}"))?;
                    }
                    Ok(())
                },
            )?);
        }
        for writer in writers {
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("CEF copy worker panicked"))??;
        }
        Ok(())
    })?;
    ensure!(
        files(target)?.len() == expected.len(),
        "extra retained CEF files"
    );
    Ok(())
}

fn copy_one(mut source: &File, dest: &Path, digest: &str) -> Result<()> {
    // Write only to inventory names. A killed process can leave a prefix of a
    // known file, never an anonymous temporary file in the strict CEF directory.
    let len = source.metadata()?.len();
    if dest.try_exists()? {
        let existing = pin_file(dest)?;
        verify_private_file(&existing)?;
        let copied = existing.metadata()?.len();
        if copied == len {
            ensure!(sha256(&existing)? == digest, "wrong retained CEF file");
            return Ok(());
        }
        ensure!(
            copied < len && sha256(&existing)? == sha256(source.take(copied))?,
            "unexpected bytes in incomplete CEF file"
        );
        source.rewind()?;
        drop(existing);
        std::fs::remove_file(dest)?;
    }
    let mut output = create_private_file(dest)?;
    verify_private_file(&output)?;
    ensure!(
        std::io::copy(&mut source, &mut output)? == len,
        "short CEF copy"
    );
    output.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
