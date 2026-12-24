use std::fs;
use std::io;
use std::path::Path;

use crate::scan::Version;

const TRASH: &str = ".chugun-trash";

/// Renaming first keeps a crash from leaving a half-deleted directory under a valid unit name.
pub(crate) fn remove_version(profile: &Path, version: &Version) -> io::Result<()> {
    let trash = profile.join(TRASH);
    fs::create_dir_all(&trash)?;
    let dest = trash.join(format!("{}-{}", version.pkg, version.hash));
    fs::create_dir_all(&dest)?;
    for (i, path) in version.paths().enumerate() {
        fs::rename(path, dest.join(i.to_string()))?;
    }
    fs::remove_dir_all(dest)
}

pub(crate) fn purge_trash(profile: &Path) -> io::Result<()> {
    match fs::remove_dir_all(profile.join(TRASH)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub(crate) fn remove_empty_trash(profile: &Path) -> io::Result<()> {
    match fs::remove_dir(profile.join(TRASH)) {
        Err(e)
            if !matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Err(e)
        }
        _ => Ok(()),
    }
}
