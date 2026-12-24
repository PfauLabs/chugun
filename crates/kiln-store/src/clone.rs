use std::io;
use std::path::Path;

/// Makes `dst` a copy of `src` that shares its space. `dst` must not exist.
///
/// # Errors
/// Returns an error when the file system cannot clone, or when `dst` exists.
#[cfg(target_os = "macos")]
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    reflink_copy::reflink(src, dst)
}

/// Many Linux file systems, such as ext4, have no clone, so a copy stands in for it.
///
/// # Errors
/// Returns an error when the copy cannot be made.
#[cfg(target_os = "linux")]
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    reflink_copy::reflink_or_copy(src, dst).map(|_| ())
}

/// # Errors
/// Always, because kiln knows no clone here.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn clone_file(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
