//! Starts a unit from the incremental state that another target directory has for it. rustc
//! decides whether the state fits. A session holds the rustc version and a hash of the options
//! that can change an output, and rustc compares each input with the state.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use kiln_action::files::present;
use kiln_store::clone_extents;

/// rustc writes these files before it gives a session its final name.
const NEEDED: [&str; 3] = ["dep-graph.bin", "query-cache.bin", "work-products.bin"];

/// A copy that is not complete. rustc reads no directory with this name.
const STAGING: &str = "seeding";

/// A session that rustc finished: `<state>/<crate>-<id>/s-<time>-<random>-<hash>`.
pub struct Finished {
    /// `<crate>-<id>`, which names the crate, its metadata and the rustc version.
    pub crate_id: OsString,
    pub name: String,
    pub path: PathBuf,
}

/// The finished sessions of a state directory. rustc never reads a session with the suffix
/// `working`.
///
/// # Errors
/// Returns an error when a directory that exists cannot be listed.
pub fn finished(state: &Path) -> io::Result<Vec<Finished>> {
    let mut found = Vec::new();
    for unit in list(state)?.unwrap_or_default() {
        if !unit.file_type()?.is_dir() {
            continue;
        }
        for session in list(&unit.path())?.unwrap_or_default() {
            let name = session.file_name().to_string_lossy().into_owned();
            let is_lock = Path::new(&name).extension().is_some_and(|e| e == "lock");
            if name.starts_with("s-") && !name.ends_with("-working") && !is_lock {
                found.push(Finished {
                    crate_id: unit.file_name(),
                    name,
                    path: session.path(),
                });
            }
        }
    }
    Ok(found)
}

/// Clones the newest session of each crate id from `donors` into `state`, which has none. Returns
/// the donor of the newest one. A donor that is gone, busy or incomplete is left out.
///
/// # Errors
/// Returns an error when a donor or `state` cannot be read or written. `state` then has whole
/// sessions only.
pub fn seed(state: &Path, donors: &[PathBuf]) -> io::Result<Option<PathBuf>> {
    let mut sessions = Vec::new();
    for donor in donors {
        sessions.extend(finished(donor)?.into_iter().map(|s| (s, donor)));
    }
    // The time in the name has a fixed length, so the order of the text is the order of time.
    sessions.sort_by(|(a, _), (b, _)| b.name.cmp(&a.name));
    let staging = state.join(STAGING);
    let mut seeded = BTreeSet::new();
    let mut newest = None;
    for (session, donor) in sessions {
        if seeded.contains(&session.crate_id) {
            continue;
        }
        present(fs::remove_dir_all(&staging))?;
        if adopt(&session, &staging, &state.join(&session.crate_id))? {
            seeded.insert(session.crate_id);
            newest.get_or_insert_with(|| donor.clone());
        }
    }
    present(fs::remove_dir_all(&staging))?;
    Ok(newest)
}

/// Makes the copy under another name and renames it, so a session with a final name is whole.
/// The shared lock is the one that rustc takes to read a session: no rustc removes the session
/// while kiln holds it. Another process can still delete the files, so the list of the files
/// has to be the same after the copy.
fn adopt(session: &Finished, staging: &Path, crate_dir: &Path) -> io::Result<bool> {
    let Some((stem, _)) = session.name.rsplit_once('-') else {
        return Ok(false);
    };
    let lock_name = format!("{stem}.lock");
    let Some(lock) = present(File::open(session.path.with_file_name(&lock_name)))? else {
        return Ok(false);
    };
    match lock.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let Some(names) = plain_files(&session.path)? else {
        return Ok(false);
    };
    if !NEEDED.iter().all(|n| names.contains(&OsString::from(n))) {
        return Ok(false);
    }
    fs::create_dir_all(staging)?;
    for name in &names {
        match clone_extents(&session.path.join(name), &staging.join(name)) {
            Ok(()) => {}
            Err(e) if cannot_serve(e.kind()) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    if plain_files(&session.path)? != Some(names) {
        return Ok(false);
    }
    fs::create_dir_all(crate_dir)?;
    // rustc deletes a session without a lock file.
    File::create(crate_dir.join(&lock_name))?;
    fs::rename(staging, crate_dir.join(&session.name))?;
    Ok(true)
}

/// The file went away, or a clone from there to here is not possible.
fn cannot_serve(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::NotFound | ErrorKind::Unsupported | ErrorKind::CrossesDevices
    )
}

/// The names in a session. `None` when the session is gone, or holds something other than plain
/// files, which no rustc writes.
fn plain_files(dir: &Path) -> io::Result<Option<BTreeSet<OsString>>> {
    let Some(entries) = list(dir)? else {
        return Ok(None);
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        if !entry.file_type()?.is_file() {
            return Ok(None);
        }
        names.insert(entry.file_name());
    }
    Ok(Some(names))
}

fn list(dir: &Path) -> io::Result<Option<Vec<fs::DirEntry>>> {
    present(fs::read_dir(dir))?
        .map(Iterator::collect)
        .transpose()
}
