use std::io;
use std::path::Path;

/// Clones a file, and never copies its bytes. `dst` must not exist.
///
/// # Errors
/// Returns `Unsupported` when the file system has no clones, and each other error of the clone.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn clone_extents(src: &Path, dst: &Path) -> io::Result<()> {
    reflink_copy::reflink(src, dst)
}

/// Clones a file, and never copies its bytes.
///
/// # Errors
/// Always returns `Unsupported`.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn clone_extents(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Makes `dst` a copy of `src`. Many Linux file systems, such as ext4, have no clone, so a copy
/// of the bytes stands in for it there. `dst` must not exist.
///
/// # Errors
/// Returns an error when the copy cannot be made.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    if cfg!(target_os = "linux") {
        reflink_copy::reflink_or_copy(src, dst).map(|_| ())
    } else {
        clone_extents(src, dst)
    }
}
