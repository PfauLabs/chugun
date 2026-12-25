//! Puts a compressed copy in the place of a file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::files::present;
use chugun_action::snapshot::Fingerprint;
use chugun_store::os;

use crate::disk;

/// A file with every name that it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loose {
    pub path: PathBuf,
    pub other_names: Vec<PathBuf>,
}

impl Loose {
    pub fn names(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.path).chain(&self.other_names)
    }
}

/// A copy with the bytes of the file, ready to take its place.
pub struct Ready<'a> {
    file: &'a Loose,
    copy: PathBuf,
    before: Fingerprint,
}

impl<'a> Ready<'a> {
    /// Compares each byte. `None` when the copy differs, or when the file changed since `before`
    /// or is gone. A build can run at the same time.
    ///
    /// # Errors
    /// Returns an error when a file cannot be read or changed.
    pub fn check(file: &'a Loose, copy: PathBuf, before: Fingerprint) -> io::Result<Option<Self>> {
        present(Self::compare(file, copy, before)).map(Option::flatten)
    }

    fn compare(file: &'a Loose, copy: PathBuf, before: Fingerprint) -> io::Result<Option<Self>> {
        let meta = fs::metadata(&file.path)?;
        fs::set_permissions(&copy, meta.permissions())?;
        os::set_modified(&copy, meta.modified()?)?;
        let same = disk::same_bytes(&file.path, &copy)? && Fingerprint::of(&file.path)? == before;
        Ok(same.then_some(Self { file, copy, before }))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.file.path
    }

    /// The space of the file and the space of the copy, each one alone.
    ///
    /// # Errors
    /// Returns an error when one of them cannot be examined.
    pub fn space(&self) -> io::Result<(u64, u64)> {
        let space = |path: &Path| disk::footprint(path).map(|found| found.bytes);
        Ok((space(&self.file.path)?, space(&self.copy)?))
    }

    /// Replaces the file under each of its names. A plain rename would bring back a file that `rm` or
    /// `cargo clean` deleted a moment ago, so each step is an exchange. The caller makes sure that no build runs.
    /// Returns false when the file changed since the check.
    ///
    /// # Errors
    /// Returns an error when an exchange fails. Each name then has the old file or the new one.
    pub fn place(self) -> io::Result<bool> {
        let unchanged = |path: &Path| Fingerprint::of(path).is_ok_and(|now| now == self.before);
        if !self.file.names().all(|path| unchanged(path)) {
            return Ok(false);
        }
        for (i, name) in self.file.other_names.iter().enumerate() {
            let link = self.copy.with_extension(format!("link{i}"));
            fs::hard_link(&self.copy, &link)?;
            os::exchange(&link, name)?;
        }
        os::exchange(&self.copy, &self.file.path)?;
        Ok(true)
    }
}

/// Brings the copies to the disk, so that a power loss after the rename leaves no empty file.
///
/// # Errors
/// Returns an error when a copy cannot be written out.
pub fn settle(ready: &[Ready<'_>]) -> io::Result<()> {
    // Only a handle that can write brings a file to the disk there, and such an open unpacks it.
    // After a power loss, a file can then be as damaged as one that rustc just wrote.
    if cfg!(windows) {
        return Ok(());
    }
    for copy in ready {
        os::sync_file(&copy.copy)?;
    }
    // One full flush covers the cache of the drive for all of them.
    ready.last().map_or(Ok(()), |last| os::flush(&last.copy))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Case {
        dir: tempfile::TempDir,
        file: Loose,
    }

    impl Case {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let file = Loose {
                path: dir.path().join("file"),
                other_names: vec![dir.path().join("name")],
            };
            fs::write(&file.path, "bytes").unwrap();
            fs::hard_link(&file.path, dir.path().join("name")).unwrap();
            Self { dir, file }
        }

        fn copy(&self, bytes: &str) -> PathBuf {
            let copy = self.dir.path().join("copy");
            fs::write(&copy, bytes).unwrap();
            copy
        }

        fn check(&self, bytes: &str) -> Option<Ready<'_>> {
            let before = Fingerprint::of(&self.file.path).unwrap();
            Ready::check(&self.file, self.copy(bytes), before).unwrap()
        }

        /// Writes until the time of the file moves on. Two writes in one tick of the file system look
        /// the same.
        fn write_later(&self, bytes: &str) {
            let before = Fingerprint::of(&self.file.path).unwrap();
            while Fingerprint::of(&self.file.path).unwrap() == before {
                fs::write(&self.file.path, bytes).unwrap();
            }
        }

        fn text(&self) -> [String; 2] {
            ["file", "name"].map(|name| fs::read_to_string(self.dir.path().join(name)).unwrap())
        }
    }

    #[test]
    fn a_copy_takes_the_place_of_each_name() {
        let case = Case::new();
        let before = fs::metadata(&case.file.path).unwrap().modified().unwrap();
        let ready = case.check("bytes").unwrap();
        settle(std::slice::from_ref(&ready)).unwrap();
        assert!(ready.place().unwrap());
        assert_eq!(case.text(), ["bytes", "bytes"]);
        let inode = |path: &Path| Fingerprint::of(path).unwrap();
        assert_eq!(inode(&case.file.path), inode(&case.file.other_names[0]));
        let after = fs::metadata(&case.file.path).unwrap();
        assert_eq!(after.modified().unwrap(), before);
    }

    #[test]
    fn a_copy_with_other_bytes_is_never_ready() {
        for bytes in ["bytez", "byte", "bytes and more", ""] {
            assert!(Case::new().check(bytes).is_none(), "{bytes}");
        }
    }

    #[test]
    fn a_file_that_changes_or_goes_after_the_check_stays() {
        let case = Case::new();
        let ready = case.check("bytes").unwrap();
        case.write_later("newer");
        assert!(!ready.place().unwrap());
        assert_eq!(case.text(), ["newer", "newer"]);

        let case = Case::new();
        let ready = case.check("bytes").unwrap();
        fs::remove_file(&case.file.other_names[0]).unwrap();
        assert!(!ready.place().unwrap());
        assert_eq!(fs::read_to_string(&case.file.path).unwrap(), "bytes");

        let case = Case::new();
        let before = Fingerprint::of(&case.file.path).unwrap();
        case.write_later("bytes");
        let ready = Ready::check(&case.file, case.copy("bytes"), before).unwrap();
        assert!(ready.is_none(), "a write since the first look");
        fs::remove_file(&case.file.path).unwrap();
        let gone = os::exchange(&case.copy("bytes"), &case.file.path).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        assert!(!case.file.path.exists());
        assert!(
            Ready::check(&case.file, case.copy("bytes"), before)
                .unwrap()
                .is_none()
        );
    }
}
