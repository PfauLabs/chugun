//! A platform without btrfs.

use std::fs::File;
use std::io;

/// # Errors
/// Returns no error.
pub fn compress(_file: &File) -> io::Result<bool> {
    Ok(false)
}
