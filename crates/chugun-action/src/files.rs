//! Reads of files that can be absent.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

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
