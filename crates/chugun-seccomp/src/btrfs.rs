//! The compression of one file by btrfs, and the shared space of equal parts of files.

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

/// `struct file_dedupe_range` of `linux/fs.h` with one `struct file_dedupe_range_info`.
#[repr(C)]
struct DedupeRange {
    src_offset: u64,
    src_length: u64,
    dest_count: u16,
    reserved1: u16,
    reserved2: u32,
    dest_fd: i64,
    dest_offset: u64,
    bytes_deduped: u64,
    status: i32,
    reserved: u32,
}

/// The part of [`DedupeRange`] before the first destination. The number of the call holds its size.
#[repr(C)]
struct DedupeHead {
    src_offset: u64,
    src_length: u64,
    dest_count: u16,
    reserved1: u16,
    reserved2: u32,
}

/// `FIDEDUPERANGE` of `linux/fs.h`.
const DEDUPE_RANGE: libc::Ioctl = libc::_IOWR::<DedupeHead>(0x94, 54);

/// Lets `length` bytes of `to` take the space of the same bytes in `from`. Each side is a file and an
/// offset. The kernel locks both files and compares the bytes first, so no content ever changes. The
/// modification time and the change time stay too. False when the bytes differ, when the file system
/// cannot share these parts, or when `to` belongs to another user.
///
/// # Errors
/// Returns each other error of the file system.
pub fn share_range(from: (&File, u64), to: (&File, u64), length: u64) -> io::Result<bool> {
    let mut range = DedupeRange {
        src_offset: from.1,
        src_length: length,
        dest_count: 1,
        reserved1: 0,
        reserved2: 0,
        dest_fd: i64::from(to.0.as_raw_fd()),
        dest_offset: to.1,
        bytes_deduped: 0,
        status: 0,
        reserved: 0,
    };
    // SAFETY: both descriptors are open. The kernel reads and writes the head and `dest_count`
    // destinations, and the local above has the layout of a head with one of them.
    let done = unsafe { libc::ioctl(from.0.as_raw_fd(), DEDUPE_RANGE, &raw mut range) };
    let error = match (done, range.status) {
        // 1 is `FILE_DEDUPE_RANGE_DIFFERS`.
        (0, 0 | 1) => return Ok(range.status == 0 && range.bytes_deduped == length),
        (0, status) => io::Error::from_raw_os_error(status.saturating_neg()),
        _ => io::Error::last_os_error(),
    };
    match error.raw_os_error() {
        Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM) => Ok(false),
        _ => Err(error),
    }
}
