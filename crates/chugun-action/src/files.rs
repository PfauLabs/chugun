//! Reads of files that can be absent, and writes that no reader sees half done.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP: AtomicU64 = AtomicU64::new(0);

/// The text of the file. `None` when nothing exists at the path.
///
/// # Errors
/// Returns an error when the file exists and cannot be read as text.
pub fn read_if_present(path: &Path) -> io::Result<Option<String>> {
    present(fs::read_to_string(path))
}

/// Turns the error of an absent file into `None`.
///
/// # Errors
/// Returns each other error.
pub fn present<T>(answer: io::Result<T>) -> io::Result<Option<T>> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writes the file under a temporary name and renames it, so a reader finds the old file or the
/// new one. Makes the directory when it is absent.
///
/// # Errors
/// Returns an error when the directory or the file cannot be written.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let number = TEMP.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".tmp-{}-{number}", process::id()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}
