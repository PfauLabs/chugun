//! What a file takes on the disk.

use std::fs::Metadata;
use std::path::Path;

/// The space of one file, without regard to clones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footprint {
    pub bytes: u64,
    /// The file system keeps the file compressed, and each program reads the plain bytes.
    pub compressed: bool,
}

impl Footprint {
    /// `meta` is that of the path itself, not of what a symbolic link names.
    #[must_use]
    pub fn of(path: &Path, meta: &Metadata) -> Self {
        if meta.is_file()
            && let Some(compressed) = compressed_bytes(path, meta)
        {
            return Self {
                bytes: compressed,
                compressed: true,
            };
        }
        Self {
            bytes: allocated(meta),
            compressed: false,
        }
    }
}

#[cfg(unix)]
fn allocated(meta: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    meta.blocks() * 512
}

/// The metadata does not hold the number of the clusters.
#[cfg(windows)]
fn allocated(meta: &Metadata) -> u64 {
    meta.len()
}

#[cfg(target_os = "macos")]
fn compressed_bytes(_path: &Path, meta: &Metadata) -> Option<u64> {
    use std::os::macos::fs::MetadataExt as _;
    const COMPRESSED: u32 = 0x20;
    // With another flag, such as the one that locks a file, a clone of it could not be changed.
    (meta.st_flags() == COMPRESSED).then(|| allocated(meta))
}

/// A part of a file that btrfs keeps in one piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Extent {
    /// The place on the disk. Two files with the same place share the space. It is 0 while the bytes are
    /// only in the memory.
    pub place: u64,
    pub offset: u64,
    /// The plain length, up to the end of the last block.
    pub length: u64,
    pub compressed: bool,
    /// The most that the extent can take on the disk. Only root can ask for the length of a compressed
    /// one, and the start of the next extent of the file is a limit for it.
    pub stored: u64,
}

/// The parts of a file on btrfs, in their order. Empty on another file system.
///
/// # Errors
/// Returns an error when the file system does not answer.
#[cfg(target_os = "linux")]
pub fn extents(file: &std::fs::File) -> std::io::Result<Vec<Extent>> {
    use fiemap::{Fiemap, FiemapExtentFlags};

    const BTRFS: u64 = 0x9123_683E;
    if u64::try_from(rustix::fs::fstatfs(file)?.f_type) != Ok(BTRFS) {
        return Ok(Vec::new());
    }
    let mut extents = Vec::new();
    for extent in Fiemap::new(file) {
        let extent = extent?;
        extents.push(Extent {
            place: extent.fe_physical,
            offset: extent.fe_logical,
            length: extent.fe_length,
            compressed: extent.fe_flags.contains(FiemapExtentFlags::ENCODED),
            stored: extent.fe_length,
        });
    }
    extents.sort_unstable();
    let starts: Vec<u64> = extents.iter().skip(1).map(|extent| extent.place).collect();
    for (extent, next) in extents.iter_mut().zip(starts) {
        if extent.compressed {
            extent.stored = extent.stored.min(next - extent.place);
        }
    }
    extents.sort_unstable_by_key(|extent| extent.offset);
    Ok(extents)
}

/// # Errors
/// Returns no error.
#[cfg(not(target_os = "linux"))]
pub fn extents(_file: &std::fs::File) -> std::io::Result<Vec<Extent>> {
    Ok(Vec::new())
}

/// The blocks of a file are those of its plain bytes on btrfs. The answer is never too low. `None` also
/// when the file system does not answer.
#[cfg(target_os = "linux")]
fn compressed_bytes(path: &Path, _meta: &Metadata) -> Option<u64> {
    let extents = extents(&std::fs::File::open(path).ok()?).ok()?;
    let compressed = extents.iter().any(|extent| extent.compressed);
    compressed.then(|| extents.iter().map(|extent| extent.stored).sum())
}

#[cfg(windows)]
fn compressed_bytes(path: &Path, meta: &Metadata) -> Option<u64> {
    let bytes = chugun_seccomp::windows::stored_bytes(path).ok()?;
    (bytes < meta.len()).then_some(bytes)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn compressed_bytes(_path: &Path, _meta: &Metadata) -> Option<u64> {
    None
}
