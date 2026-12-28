//! What the file system says about one file.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use chugun_store::Footprint;

const BUFFER: usize = 1 << 20;

/// A smaller file saves less than its handling costs.
const WORTH: u64 = 16 << 10;

#[cfg(target_os = "macos")]
fn has_flag(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt as _;
    meta.st_flags() != 0
}

#[cfg(not(target_os = "macos"))]
fn has_flag(_meta: &fs::Metadata) -> bool {
    false
}

/// True for a plain file that a compressed copy could replace. A file with a flag, such as the
/// one that locks it, stays as it is.
#[must_use]
pub fn is_loose(path: &Path, meta: &fs::Metadata) -> bool {
    is_worth(meta) && !has_flag(meta) && !Footprint::of(path, meta).compressed
}

#[must_use]
pub fn is_worth(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.len() >= WORTH
}

/// # Errors
/// Returns an error when the file cannot be examined.
pub fn footprint(path: &Path) -> io::Result<Footprint> {
    Ok(Footprint::of(path, &fs::symlink_metadata(path)?))
}

/// # Errors
/// Returns an error when a file cannot be read.
pub fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let open = |path| Ok::<_, io::Error>(BufReader::with_capacity(BUFFER, File::open(path)?));
    let (mut a, mut b) = (open(a)?, open(b)?);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let n = left.len().min(right.len());
        if n == 0 {
            return Ok(left.is_empty() && right.is_empty());
        }
        if left.get(..n) != right.get(..n) {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_other_byte_at_any_place_is_a_difference() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let bytes = vec![7u8; 2 * BUFFER + 3];
        fs::write(&a, &bytes).unwrap();
        fs::write(&b, &bytes).unwrap();
        assert!(same_bytes(&a, &b).unwrap());
        for at in [0, BUFFER - 1, BUFFER, 2 * BUFFER + 2] {
            let mut other = bytes.clone();
            other[at] = 8;
            fs::write(&b, other).unwrap();
            assert!(!same_bytes(&a, &b).unwrap(), "{at}");
        }
        fs::write(&b, &bytes[1..]).unwrap();
        assert!(!same_bytes(&a, &b).unwrap());
        assert!(!same_bytes(&b, &a).unwrap());
    }
}
