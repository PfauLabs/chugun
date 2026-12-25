use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, hash_file};
use chugun_store::os;
use sha2::{Digest as _, Sha256};

use crate::key::Literal;

/// Digest of the names and contents under `root`: for each entry, its relative name, its
/// type, its permission bits, and its bytes or link text. The mtime is not part of the
/// digest, so a touched but equal file keeps the key. A path in `excluded` and everything
/// under it is skipped.
///
/// # Errors
/// Returns an error when a directory or file cannot be read.
pub(crate) fn digest(root: &Path, excluded: &[PathBuf]) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    walk(root, root, excluded, &mut hasher)?;
    Ok(hasher.finalize().into())
}

fn field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn walk(root: &Path, dir: &Path, excluded: &[PathBuf], hasher: &mut Sha256) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if excluded.iter().any(|e| path.starts_with(e)) {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let meta = fs::symlink_metadata(&path)?;
        field(hasher, rel.as_os_str().as_encoded_bytes());
        let kind = meta.file_type();
        if kind.is_dir() {
            field(hasher, b"d");
            field(hasher, &(os::mode_bits(&meta) & 0o7777).to_le_bytes());
            walk(root, &path, excluded, hasher)?;
        } else if kind.is_symlink() {
            field(hasher, b"l");
            field(hasher, fs::read_link(&path)?.as_os_str().as_encoded_bytes());
        } else if kind.is_file() {
            field(hasher, b"f");
            field(hasher, &(os::mode_bits(&meta) & 0o7777).to_le_bytes());
            field(hasher, hash_file(&path)?.as_bytes());
        } else {
            field(hasher, b"o");
        }
    }
    Ok(())
}

/// Reads one allowed literal as the key holds it.
#[must_use]
pub(crate) fn literal(path: &Path) -> Literal {
    match fs::metadata(path) {
        Err(_) => Literal::Absent,
        Ok(m) if m.is_dir() => Literal::Dir,
        Ok(m) if m.is_file() => {
            hash_file(path).map_or(Literal::Unreadable, |d| Literal::File(*d.as_bytes()))
        }
        Ok(_) => Literal::Unreadable,
    }
}

#[must_use]
pub(crate) fn file_digest(path: &Path) -> Option<Digest> {
    hash_file(path).ok()
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    use super::digest;

    #[test]
    fn a_touched_file_with_equal_content_keeps_the_digest_and_a_changed_one_moves_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "x").unwrap();
        let before = digest(dir.path(), &[]).unwrap();
        let later = SystemTime::now() + Duration::from_secs(3600);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(digest(dir.path(), &[]).unwrap(), before);
        fs::write(&file, "y").unwrap();
        assert_ne!(digest(dir.path(), &[]).unwrap(), before);
    }
}
