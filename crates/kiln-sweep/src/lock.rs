use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;

enum Attempt {
    Missing,
    Busy,
    Held(File),
}

pub enum ProfileLock {
    /// No Cargo uses the profile while the files are open.
    Acquired(Vec<File>),
    Held,
    NoLockFile,
}

pub(crate) enum UnitLock {
    Acquired(Option<File>),
    Busy,
}

/// Cargo holds `.cargo-build-lock` (exclusive, or shared with fine-grain locking)
/// and `.cargo-lock` (shared) for a whole build. An exclusive `flock` on either
/// file fails while any Cargo process uses the profile.
///
/// # Errors
/// Returns an error when a lock file cannot be opened.
pub fn lock_profile(profile: &Path) -> io::Result<ProfileLock> {
    let mut held = Vec::new();
    for name in [".cargo-build-lock", ".cargo-lock"] {
        match attempt(&profile.join(name))? {
            Attempt::Held(file) => held.push(file),
            Attempt::Busy => return Ok(ProfileLock::Held),
            Attempt::Missing => {}
        }
    }
    if held.is_empty() {
        return Ok(ProfileLock::NoLockFile);
    }
    Ok(ProfileLock::Acquired(held))
}

/// Cargo keeps `build/<pkg>/<hash>/.lock` shared while it compiles that unit.
/// A missing lock file counts as free.
pub(crate) fn lock_unit(unit_dir: &Path) -> io::Result<UnitLock> {
    Ok(match attempt(&unit_dir.join(".lock"))? {
        Attempt::Held(file) => UnitLock::Acquired(Some(file)),
        Attempt::Busy => UnitLock::Busy,
        Attempt::Missing => UnitLock::Acquired(None),
    })
}

fn attempt(path: &Path) -> io::Result<Attempt> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Attempt::Missing),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => Ok(Attempt::Held(file)),
        Err(TryLockError::WouldBlock) => Ok(Attempt::Busy),
        Err(TryLockError::Error(e)) => Err(e),
    }
}
