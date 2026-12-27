use std::fs::{self, File};
use std::io::ErrorKind;
use std::time::{Duration, SystemTime};

use super::{Coord, free, open_lock_file};
use crate::error::{Context, Result};

/// The store lock. A wrapper holds it shared while it writes its lease or a manifest line, and
/// during a whole publish. The collector takes it exclusive for moments only, because each wrapper
/// waits meanwhile. A collector of chugun 0.4.5 or older holds it exclusive for its whole run.
pub struct GcGuard {
    _file: File,
}

/// The time between two collections that chugun starts by itself.
const INTERVAL: Duration = Duration::from_hours(1);

impl Coord {
    /// True when the last claim is old. The caller then starts a collection. A new store waits
    /// one interval. Two callers can both get true, and the lock of the collector then runs their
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
        let held = free(&file).context("compact lock")?;
        Ok(held.then_some(file))
    }

    /// Only the holder deletes records or moves the files of objects. No build waits for this lock.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn collector_lock(&self) -> Result<File> {
        let file = open_lock_file(&self.root.join("collect.lock"))?;
        file.lock().context("collector lock")?;
        Ok(file)
    }

    /// Blocks during a moment of the collector.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn gc_shared(&self) -> Result<GcGuard> {
        let file = open_lock_file(&self.root.join("gc.lock"))?;
        file.lock_shared().context("store lock")?;
        Ok(GcGuard { _file: file })
    }

    /// The store lock for the collector. `None` while a wrapper is in its shared section. Each
    /// wrapper that wants the lock waits for the drop of the guard, so the holder does only work
    /// whose time does not depend on the size of the store.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn quiet_moment(&self) -> Result<Option<GcGuard>> {
        let file = open_lock_file(&self.root.join("gc.lock"))?;
        let held = free(&file).context("store lock")?;
        Ok(held.then_some(GcGuard { _file: file }))
    }
}
