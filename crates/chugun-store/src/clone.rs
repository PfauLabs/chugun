use std::io;
use std::path::Path;

/// Makes `dst` a copy of `src`. ext4 and NTFS have no clone, so a copy of the bytes stands in for
/// it on Linux and Windows. `dst` must not exist.
///
/// # Errors
/// Returns an error when the copy cannot be made.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    if cfg!(any(target_os = "linux", windows)) {
        reflink_copy::reflink_or_copy(src, dst).map(|_| ())
    } else {
        reflink_copy::reflink(src, dst)
    }
}

/// What a file system without clones answers.
#[cfg(unix)]
const REFUSED: [i32; 4] = {
    use rustix::io::Errno;
    [
        Errno::OPNOTSUPP.raw_os_error(),
        Errno::NOTTY.raw_os_error(),
        Errno::XDEV.raw_os_error(),
        Errno::INVAL.raw_os_error(),
    ]
};

/// `ERROR_INVALID_FUNCTION`, `ERROR_NOT_SAME_DEVICE`, `ERROR_NOT_SUPPORTED`,
/// `ERROR_INVALID_PARAMETER` and `ERROR_BLOCK_TOO_MANY_REFERENCES`.
#[cfg(windows)]
const REFUSED: [i32; 5] = [1, 17, 50, 87, 347];

/// Makes `dst` a clone of `src`. False when no clone is possible there. It never copies the bytes.
/// `dst` must not exist.
///
/// # Errors
/// Returns each other error of the clone.
pub fn share_file(src: &Path, dst: &Path) -> io::Result<bool> {
    let refused = |e: &io::Error| e.raw_os_error().is_some_and(|code| REFUSED.contains(&code));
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
