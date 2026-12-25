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

/// The blocks of a file are those of its plain bytes on btrfs, and only root can ask for the length
/// of a compressed extent. The start of the next extent on the disk is a limit for it, so the
/// answer is never too low. `None` also when the file system does not answer.
#[cfg(target_os = "linux")]
fn compressed_bytes(path: &Path, _meta: &Metadata) -> Option<u64> {
    use fiemap::{Fiemap, FiemapExtentFlags};

    const BTRFS: u64 = 0x9123_683E;
    let file = std::fs::File::open(path).ok()?;
    if u64::try_from(rustix::fs::fstatfs(&file).ok()?.f_type) != Ok(BTRFS) {
        return None;
    }
    let mut extents = Vec::new();
    for extent in Fiemap::new(&file) {
        let extent = extent.ok()?;
        let encoded = extent.fe_flags.contains(FiemapExtentFlags::ENCODED);
        extents.push((extent.fe_physical, extent.fe_length, encoded));
    }
    if !extents.iter().any(|(_, _, encoded)| *encoded) {
        return None;
    }
    extents.sort_unstable();
    let next = extents.iter().skip(1).map(|(start, _, _)| Some(*start));
    let sizes = extents.iter().zip(next.chain([None]));
    Some(
        sizes
            .map(|((start, length, encoded), next)| match next {
                Some(next) if *encoded => (next - start).min(*length),
                _ => *length,
            })
            .sum(),
    )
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
