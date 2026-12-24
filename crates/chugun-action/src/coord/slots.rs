use std::fs::File;
use std::path::PathBuf;

use super::open_lock_file;
use crate::error::{Context, Result};

/// A fixed set of lock files. A held lock is one running compile on this machine.
pub(crate) struct Slots {
    dir: PathBuf,
    count: usize,
}

pub(crate) struct SlotGuard {
    file: File,
}

/// A copy of a slot descriptor that a child process inherits. Drop it right after the
/// spawn, so no later child gets the slot.
pub struct SlotHandover {
    _copies: Vec<File>,
}

impl SlotGuard {
    /// The child keeps the slot until it exits, also when this process dies first. The
    /// descriptor is a copy of the slot lock, not a new lock. `Command` passes no extra
    /// descriptor without unsafe code, so the copy loses its close-on-exec flag instead.
    ///
    /// # Errors
    /// Returns an error when the descriptor cannot be duplicated or its flags change.
    pub fn handover(&self) -> Result<SlotHandover> {
        let copy = self.file.try_clone().context("slot handover")?;
        rustix::io::fcntl_setfd(&copy, rustix::io::FdFlags::empty()).context("slot handover")?;
        Ok(SlotHandover {
            _copies: vec![copy],
        })
    }
}

impl SlotHandover {
    /// One handover that keeps both slots until the child exits.
    #[must_use]
    pub(crate) fn and(self, other: Self) -> Self {
        let Self {
            _copies: mut copies,
        } = self;
        let Self { _copies: more } = other;
        copies.extend(more);
        Self { _copies: copies }
    }
}

impl Slots {
    pub(super) fn new(dir: PathBuf, count: usize) -> Self {
        Self { dir, count }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.count
    }

    /// Tries each slot without blocking, starting at `start`.
    ///
    /// # Errors
    /// Returns an error when a lock file cannot be opened or locked.
    pub fn try_acquire(&self, start: usize) -> Result<Option<SlotGuard>> {
        for offset in 0..self.count {
            let index = (start + offset) % self.count;
            let file = open_lock_file(&self.dir.join(format!("{index}.lock")))?;
            match file.try_lock() {
                Ok(()) => return Ok(Some(SlotGuard { file })),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => return Err(e).context("slot lock"),
            }
        }
        Ok(None)
    }

    /// The number of slots that another process holds now.
    ///
    /// # Errors
    /// Returns an error when a lock file cannot be opened.
    pub fn busy(&self) -> Result<usize> {
        let mut busy = 0;
        for index in 0..self.count {
            let file = open_lock_file(&self.dir.join(format!("{index}.lock")))?;
            if file.try_lock().is_err() {
                busy += 1;
            }
        }
        Ok(busy)
    }
}

/// `CHUGUN_SLOTS`, or the available parallelism. Cargo starts as many jobs as the available
/// parallelism by default, so a lower count makes a compile wait where plain Cargo runs it.
#[must_use]
pub fn slot_count() -> usize {
    std::env::var("CHUGUN_SLOTS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
        .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
        .unwrap_or(1)
}
