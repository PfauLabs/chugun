use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use chugun_store::Footprint;

/// Apparent bytes are the file length. Physical bytes are what the file takes on the disk. A clone
/// that shares extents with a blob counts in full in its own tree, as `du` does.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Size {
    pub apparent: u64,
    pub physical: u64,
}

impl Size {
    #[must_use]
    pub fn of(path: &Path, meta: &fs::Metadata) -> Self {
        Self {
            apparent: meta.len(),
            physical: Footprint::of(path, meta).bytes,
        }
    }

    pub fn add(&mut self, other: Size) {
        self.apparent += other.apparent;
        self.physical += other.physical;
    }
}

/// The size of every file under `dir`. A file with several links counts once.
///
/// # Errors
/// Returns an error when a directory other than a missing one cannot be read.
pub fn tree(dir: &Path) -> io::Result<Size> {
    let mut total = Size::default();
    let mut seen = HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries.flatten() {
            // The entry is gone since the listing, so it uses no space.
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.nlink() < 2 || seen.insert((meta.dev(), meta.ino())) {
                total.add(Size::of(&entry.path(), &meta));
            }
        }
    }
    Ok(total)
}
