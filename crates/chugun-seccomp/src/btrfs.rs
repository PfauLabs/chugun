//! The compression of one file by btrfs.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd as _;

/// `struct btrfs_ioctl_defrag_range_args` of `linux/btrfs.h`.
#[repr(C)]
struct DefragRange {
    start: u64,
    len: u64,
    flags: u64,
    extent_thresh: u32,
    compress_type: u32,
    unused: [u32; 4],
}

/// `BTRFS_IOC_DEFRAG_RANGE`, which is `_IOW(0x94, 16, struct btrfs_ioctl_defrag_range_args)`.
const DEFRAG_RANGE: libc::Ioctl = 0x4030_9410;
const COMPRESS: u64 = 1;
const START_IO: u64 = 2;
const ZSTD: u32 = 3;

/// Makes btrfs write the file again with zstd. Its bytes, its inode and its times stay. The new
/// extents are shared with no clone. False when the file system has no such call.
///
/// # Errors
/// Returns each other error of the file system.
pub fn compress(file: &File) -> io::Result<bool> {
    let range = DefragRange {
        start: 0,
        len: u64::MAX,
        flags: COMPRESS | START_IO,
        extent_thresh: 0,
        compress_type: ZSTD,
        unused: [0; 4],
    };
    // SAFETY: the descriptor is open, and the kernel only reads the local above, which has the
    // layout and the size that the number of the call names.
    let done = unsafe { libc::ioctl(file.as_raw_fd(), DEFRAG_RANGE, &raw const range) };
    if done == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL) => Ok(false),
        _ => Err(error),
    }
}
