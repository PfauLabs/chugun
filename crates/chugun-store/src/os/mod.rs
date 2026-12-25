//! What differs between Unix and Windows. Each other module of chugun is the same on both, or names
//! the feature that a system lacks.

use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as system;

pub use system::{
    allow_execute, bytes_to_os, create_private, create_sealed, detach, end_group, end_process,
    exchange, free_bytes, hand_down, is_executable, lease_file, lock_lease, lower_priority,
    make_writable, mode_bits, protect, read_exact_at, replace_process, set_modified, sync_dir,
    sync_file, take_over, touch, try_exclusive,
};

#[cfg(windows)]
pub use chugun_seccomp::windows::available_memory;

/// What names a file on its volume, its size and its times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub links: u64,
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub modified_ns: i128,
    /// The time of the last change of the data or of an attribute. No program sets it by accident.
    pub changed_ns: i128,
}

impl Stat {
    /// Follows a symbolic link.
    ///
    /// # Errors
    /// Returns an error when the file cannot be examined.
    pub fn of(path: &Path) -> io::Result<Self> {
        Self::with(path, &fs::metadata(path)?)
    }

    /// The same for a file whose metadata is at hand.
    ///
    /// # Errors
    /// Returns an error when the file cannot be examined. On Unix, `meta` has each answer already.
    pub fn with(path: &Path, meta: &Metadata) -> io::Result<Self> {
        meta.examine(path)
    }

    /// The file itself, whatever names it has.
    #[must_use]
    pub fn inode(&self) -> (u64, u64) {
        (self.dev, self.ino)
    }
}

/// On Unix the metadata has each answer. Windows has to open the file for some of them.
trait Examine {
    fn examine(&self, path: &Path) -> io::Result<Stat>;
}

/// The path without links, in the form that Cargo and rustc print.
///
/// # Errors
/// Returns an error when the path does not exist.
pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map(system::plain_form)
}

/// Gives `to` the file `from`. A reader finds the old file or the new one.
///
/// # Errors
/// Returns an error when the file cannot be renamed.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    system::patient(|| fs::rename(from, to))
}

/// # Errors
/// Returns an error when the file is not there or cannot be removed.
pub fn remove(path: &Path) -> io::Result<()> {
    system::patient(|| fs::remove_file(path))
}
