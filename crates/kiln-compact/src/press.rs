//! Compressed copies of files, made by `ditto` of macOS.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use kiln_action::files::present;
use kiln_store::clone_file;

use crate::disk;

const DITTO: &str = "/usr/bin/ditto";
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A private directory on the volume of the files. It goes away with the value.
pub struct Stage {
    dir: PathBuf,
}

/// The start of the name of each stage, so that a later run finds the rest of a killed one.
pub const STAGE_NAME: &str = ".kiln-compact-";

impl Stage {
    /// # Errors
    /// Returns an error when the directory cannot be created.
    pub fn new(parent: &Path) -> io::Result<Self> {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("{STAGE_NAME}{}-{number}", process::id()));
        fs::create_dir_all(dir.join("plain"))?;
        Ok(Self { dir })
    }

    /// A path in the stage that nothing uses yet.
    #[must_use]
    pub fn free(&self) -> PathBuf {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        self.dir.join(format!("clone{number}"))
    }

    /// A compressed copy for each of `files`, in their order. `None` stands for a file that
    /// compression does not make smaller, or that is gone. The caller compares the bytes.
    ///
    /// # Errors
    /// Returns an error when a file cannot be cloned or when `ditto` fails.
    pub fn press(&self, files: &[&Path]) -> io::Result<Vec<Option<PathBuf>>> {
        let (plain, pressed) = (self.dir.join("plain"), self.dir.join("pressed"));
        for (i, file) in files.iter().enumerate() {
            match clone_file(file, &plain.join(i.to_string())) {
                // A build that runs now can remove the file.
                Err(_) if !file.exists() => {}
                done => done?,
            }
        }
        // Without `--noclone`, ditto clones the plain file and compresses nothing.
        let status = Command::new(DITTO)
            .args(["--noclone", "--hfsCompression"])
            .args([&plain, &pressed])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("ditto: {status}")));
        }
        let mut found = Vec::new();
        for i in 0..files.len() {
            let (before, after) = (plain.join(i.to_string()), pressed.join(i.to_string()));
            let Some(old) = present(fs::metadata(&before))? else {
                found.push(None);
                continue;
            };
            let smaller = disk::space(&fs::metadata(&after)?) < disk::space(&old);
            found.push(smaller.then_some(after));
        }
        Ok(found)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Best effort: the next run removes the directory of a dead process.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_gone_or_does_not_shrink_has_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::write(path("large"), vec![7u8; 1 << 20]).unwrap();
        fs::write(path("empty"), "").unwrap();
        let stage = Stage::new(dir.path()).unwrap();
        let files = [path("gone"), path("large"), path("empty")];
        let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        let copies = stage.press(&files).unwrap();
        let found: Vec<bool> = copies.iter().map(Option::is_some).collect();
        assert_eq!(found, [false, true, false]);
        assert!(disk::same_bytes(&path("large"), copies[1].as_ref().unwrap()).unwrap());
    }
}
