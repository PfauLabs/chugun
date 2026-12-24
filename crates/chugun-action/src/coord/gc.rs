use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::time::{Duration, SystemTime};

use super::{Coord, open_lock_file};
use crate::error::{Context, Result};

/// The store lock. A wrapper holds it shared while it writes its lease and during a whole
/// publish. The collector holds it exclusive for its whole run, so it never sees a half
/// publish or a lease that appears while it deletes.
pub struct GcGuard {
    _file: File,
}

/// The time between two collections that chugun starts by itself.
const INTERVAL: Duration = Duration::from_hours(1);

impl Coord {
    /// True when the last claim is old. The caller then starts a collection. A new store waits
    /// one interval. Two callers can both get true, and the store lock then runs their
    /// collections one after the other.
    #[must_use]
    pub fn claim_collection(&self) -> bool {
        let stamp = self.root.join("gc.stamp");
        let now = SystemTime::now();
        match fs::metadata(&stamp).and_then(|m| m.modified()) {
            Ok(last) => {
                now.duration_since(last).is_ok_and(|age| age >= INTERVAL)
                    && File::options()
                        .write(true)
                        .open(&stamp)
                        .and_then(|file| file.set_modified(now))
                        .is_ok()
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // Best effort: without the stamp, the next publish tries again.
                let _ = File::create(&stamp);
                false
            }
            Err(_) => false,
        }
    }

    /// The lock of the compression. `None` while another run holds it.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn compact_lock(&self) -> Result<Option<File>> {
        let file = open_lock_file(&self.root.join("compact.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e).context("compact lock"),
        }
    }

    /// Blocks while the collector runs.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn gc_shared(&self) -> Result<GcGuard> {
        let file = open_lock_file(&self.root.join("gc.lock"))?;
        file.lock_shared().context("store lock")?;
        Ok(GcGuard { _file: file })
    }

    /// Blocks until every wrapper has left its shared section.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn gc_exclusive(&self) -> Result<GcGuard> {
        let file = open_lock_file(&self.root.join("gc.lock"))?;
        file.lock().context("store lock")?;
        Ok(GcGuard { _file: file })
    }
}
