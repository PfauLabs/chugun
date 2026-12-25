use std::io;
use std::path::Path;

use rustix::io::Errno;

/// Makes `dst` a copy of `src`. Many Linux file systems, such as ext4, have no clone, so a copy
/// of the bytes stands in for it there. `dst` must not exist.
///
/// # Errors
/// Returns an error when the copy cannot be made.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    if cfg!(target_os = "linux") {
        reflink_copy::reflink_or_copy(src, dst).map(|_| ())
    } else {
        reflink_copy::reflink(src, dst)
    }
}

/// Makes `dst` a clone of `src`. False when no clone is possible there. It never copies the bytes.
/// `dst` must not exist.
///
/// # Errors
/// Returns each other error of the clone.
pub(crate) fn share_file(src: &Path, dst: &Path) -> io::Result<bool> {
    let refused = |e: &io::Error| {
        [Errno::OPNOTSUPP, Errno::NOTTY, Errno::XDEV, Errno::INVAL]
            .iter()
            .any(|errno| e.raw_os_error() == Some(errno.raw_os_error()))
    };
    match reflink_copy::reflink(src, dst) {
        Ok(()) => Ok(true),
        Err(e) if refused(&e) || e.kind() == io::ErrorKind::Unsupported => Ok(false),
        Err(e) => Err(e),
    }
}

/// True when the file system of `dir` gives a file that shares the bytes of another one.
///
/// # Errors
/// Returns an error when a file in `dir` cannot be written.
pub fn has_clones(dir: &Path) -> io::Result<bool> {
    let name = |kind: &str| dir.join(format!("clone-{}-{kind}", std::process::id()));
    let (from, to) = (name("from"), name("to"));
    std::fs::write(&from, [1u8; 1 << 14])?;
    let cloned = share_file(&from, &to);
    std::fs::remove_file(from)?;
    if matches!(cloned, Ok(true)) {
        std::fs::remove_file(to)?;
    }
    cloned
}
