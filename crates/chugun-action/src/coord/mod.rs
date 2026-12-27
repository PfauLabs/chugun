//! Cross-process coordination under `<store>/coord/`. Every lock is a `flock` that the
//! kernel releases when its holder dies, so no lock needs stale-lock recovery.

mod admit;
mod flight;
mod gc;
mod lease;
mod memory;
mod slots;
pub mod stats;
pub mod status;
pub mod trace;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use chugun_store::os;

use crate::digest::K1;
use crate::error::{Context, Result};

pub use admit::{Admitted, Priority, Reserve, admit, reserve};
pub use flight::{Flight, Interest, Owner, Resolved, resolve};
pub use gc::GcGuard;
pub use lease::{Lease, LeaseScan};
pub(crate) use slots::Slots;
pub use slots::{SlotHandover, slot_count};

pub struct Coord {
    root: PathBuf,
}

impl Coord {
    /// # Errors
    /// Returns an error when the coordination directory cannot be created.
    pub fn open(store: &Path) -> Result<Self> {
        let root = store.join("coord");
        fs::create_dir_all(&root).context(root.display())?;
        Ok(Self { root })
    }

    /// The last answer of the memory gate, which the processes of the store share.
    #[must_use]
    pub(crate) fn memory_answer(&self) -> PathBuf {
        self.root.join("memory")
    }

    #[must_use]
    pub(crate) fn slots(&self, count: usize) -> Slots {
        Slots::new(self.root.join("slots"), count)
    }

    /// The slots that only a speculative compile takes, one fewer than the compile slots.
    /// A compile of a real call therefore always finds a compile slot that no pre-run holds.
    #[must_use]
    pub(crate) fn speculative_slots(&self, compile_slots: usize) -> Slots {
        Slots::new(
            self.root.join("spec-slots"),
            compile_slots.saturating_sub(1),
        )
    }

    fn key_file(&self, dir: &str, k1: &K1, extension: &str) -> PathBuf {
        let (shard, name) = k1.0.shard();
        self.root
            .join(dir)
            .join(shard)
            .join(format!("{name}.{extension}"))
    }
}

/// A hold that a child can take over, see [`os::try_exclusive`].
fn exclusive(path: &Path) -> std::io::Result<Option<File>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    os::try_exclusive(path)
}

/// Takes the exclusive lock of the file when nobody holds a lock on it.
fn free(file: &File) -> std::io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context(parent.display())?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .context(path.display())
}
