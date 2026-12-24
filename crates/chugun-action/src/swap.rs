use std::ffi::OsString;
use std::fs::{self, File};
use std::path::Path;

use chugun_store::{ContentKey, Store};

use crate::error::{Context, Error, Result};

/// Replaces `dest` with a clone of the store object `key`. The bytes do not change, so the
/// replacement keeps the mode and the modification time of the file that it replaces. Cargo
/// compares that time with its own stamps, and the build stays fresh. The clone goes to a
/// temporary name beside `dest` and a rename puts it in place, so a killed process leaves
/// either the old file or the new one. On any error `dest` stays as it was.
///
/// # Errors
/// Returns an error when `dest` is not a plain file of the size of the object, or when the
/// clone cannot be made.
pub fn adopt(store: &Store, key: &ContentKey, dest: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dest).context(dest.display())?;
    let object = fs::metadata(store.object_path(key)).context(key)?;
    if !meta.is_file() || meta.len() != object.len() {
        return Err(Error::new("output is not a plain file of the object size"));
    }
    let mut name = OsString::from(".");
    name.push(dest.file_name().unwrap_or_default());
    name.push(format!(".chugunswap{}", std::process::id()));
    let tmp = dest.with_file_name(name);
    let done = store
        .clone_into(key, &tmp)
        .map_err(Error::from)
        .and_then(|()| {
            // An open for writing would unpack a compressed clone.
            File::open(&tmp)
                .and_then(|f| f.set_modified(meta.modified()?))
                .and_then(|()| fs::set_permissions(&tmp, meta.permissions()))
                .and_then(|()| fs::rename(&tmp, dest))
                .context(dest.display())
        });
    if done.is_err() {
        // Best effort: the error of the swap goes to the caller, and a leftover temp file is
        // harmless.
        let _ = fs::remove_file(&tmp);
    }
    done
}
