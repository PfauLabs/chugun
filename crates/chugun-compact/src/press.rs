//! Compressed copies of files, made by `ditto` of macOS, by btrfs or by NTFS.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use chugun_store::clone_file;

use crate::disk;

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A private directory in the store. It goes away with the value, and the collector removes the
/// one of a killed run. In a target directory it would make `cargo clean` fail.
pub struct Stage {
    dir: PathBuf,
}

impl Stage {
    /// # Errors
    /// Returns an error when the directory cannot be created.
    pub fn new(parent: &Path) -> io::Result<Self> {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("compact-{}-{number}", process::id()));
        fs::create_dir(&dir)?;
        fs::create_dir(dir.join("plain"))?;
        Ok(Self { dir })
    }

    /// A path in the stage that nothing uses yet.
    #[must_use]
    pub fn free(&self) -> PathBuf {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        self.dir.join(format!("clone{number}"))
    }

    /// A compressed copy for each of `files`, in their order. `None` stands for a file that
    /// compression does not make smaller. The caller compares the bytes.
    ///
    /// # Errors
    /// Returns an error when `ditto` fails. A file that cannot be read has its own error.
    pub fn press(&self, files: &[&Path]) -> io::Result<Vec<io::Result<Option<PathBuf>>>> {
        let (plain, pressed) = (self.dir.join("plain"), self.dir.join("pressed"));
        let mut cloned = Vec::new();
        for (i, file) in files.iter().enumerate() {
            // One file that cannot be read must not stop the others.
            let readable = File::open(file).map(drop);
            cloned.push(readable.and_then(|()| clone_file(file, &plain.join(i.to_string()))));
        }
        squeeze(&plain, &pressed)?;
        let copy = |(i, file): (usize, &&Path)| {
            let after = pressed.join(i.to_string());
            let (from, to) = (disk::footprint(file)?, disk::footprint(&after)?);
            Ok((to.compressed && to.bytes <= from.bytes).then_some(after))
        };
        let copies = cloned.into_iter().zip(files.iter().enumerate());
        Ok(copies
            .map(|(done, file)| done.and_then(|()| copy(file)))
            .collect())
    }
}

/// Fills `pressed` with a compressed copy of each file in `plain`.
#[cfg(target_os = "macos")]
fn squeeze(plain: &Path, pressed: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};

    // Without `--noclone`, ditto clones the plain file and compresses nothing.
    let status = Command::new("/usr/bin/ditto")
        .args(["--noclone", "--hfsCompression"])
        .args([plain, pressed])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("ditto: {status}")));
    }
    Ok(())
}

/// Moves the files of `plain` to `pressed` after btrfs wrote each one again. A clone gets extents
/// of its own that way, so the first file stays as it is.
#[cfg(target_os = "linux")]
fn squeeze(plain: &Path, pressed: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut started = Vec::new();
    for entry in fs::read_dir(plain)? {
        let path = entry?.path();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let file = File::options().read(true).write(true).open(&path)?;
        if chugun_seccomp::compress(&file)? {
            started.push(file);
        }
    }
    // An extent has its place on the disk only after the data is there.
    for file in started {
        rustix::fs::fsync(&file)?;
    }
    fs::rename(plain, pressed)
}

/// Moves the files of `plain` to `pressed` after NTFS compressed each one. `compact` fails for the
/// other files when it cannot do one, so its status says nothing. The caller looks at each file.
#[cfg(windows)]
fn squeeze(plain: &Path, pressed: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};

    fs::rename(plain, pressed)?;
    Command::new("compact")
        .args(["/C", "/I", "/Q", "/EXE:XPRESS16K", "*"])
        .current_dir(pressed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    Ok(())
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Best effort: the collector removes an old one.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_gone_or_does_not_shrink_has_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::write(path("large"), vec![7u8; 1 << 20]).unwrap();
        fs::write(path("empty"), "").unwrap();
        if !crate::can_compress(dir.path()).unwrap() {
            return;
        }
        let stage = Stage::new(dir.path()).unwrap();
        let files = [path("gone"), path("large"), path("empty")];
        let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        let copies = stage.press(&files).unwrap();
        let [Err(gone), Ok(Some(large)), Ok(None)] = &copies[..] else {
            panic!("{copies:?}");
        };
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        assert!(disk::same_bytes(&path("large"), large).unwrap());
        let found = disk::footprint(large).unwrap();
        assert!(found.compressed && found.bytes < 1 << 19, "{found:?}");
        assert!(!disk::footprint(&path("large")).unwrap().compressed);
    }
}
