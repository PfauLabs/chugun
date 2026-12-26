use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::digest::KeyHasher;
use chugun_action::files::present;
#[cfg(unix)]
use chugun_action::files::read_if_present;
use chugun_store::os;

const DEFAULT_DISK_GIB: u64 = 16;
const RUNNERS: usize = 2;

/// One directory per worktree under `<store>/spec/`. The `lock` file is held by the live runner
/// of the worktree for its whole life. The `pids` file holds the runner pid and the process
/// group of its Cargo child, one per line. They are valid only while the lock is held.
pub struct Dir {
    pub path: PathBuf,
}

impl Dir {
    /// # Errors
    /// Returns an error when the directory cannot be created.
    pub fn open(store: &Path, worktree: &Path) -> io::Result<Self> {
        let mut h = KeyHasher::new("spec-dir/v1");
        h.os("worktree", worktree.as_os_str());
        let path = store.join("spec").join(h.finish().short::<16>());
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    #[must_use]
    pub fn target(&self, kind: &str) -> PathBuf {
        self.path.join(format!("target-{kind}"))
    }

    /// # Errors
    /// Returns an error when the directory is gone.
    #[cfg(windows)]
    pub fn job_name(&self) -> io::Result<String> {
        let mut h = KeyHasher::new("spec-job/v1");
        h.os("dir", os::canonical(&self.path)?.as_os_str());
        Ok(format!(
            r"Global\chugun-prerun-{}",
            h.finish().short::<16>()
        ))
    }

    fn lock_path(&self) -> PathBuf {
        self.path.join("lock")
    }

    fn pids_path(&self) -> PathBuf {
        self.path.join("pids")
    }

    /// Takes the run lock without waiting. `None` means that another runner is live.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened.
    pub fn claim(&self) -> io::Result<Option<File>> {
        os::try_exclusive(&self.lock_path())
    }

    /// True when a runner holds the lock now.
    #[must_use]
    pub fn live(&self) -> bool {
        matches!(self.claim(), Ok(None))
    }

    /// # Errors
    /// Returns an error when the file cannot be written.
    pub fn write_pids(&self, runner: u32, child_group: Option<u32>) -> io::Result<()> {
        let text = match child_group {
            Some(group) => format!("{runner}\n{group}\n"),
            None => format!("{runner}\n"),
        };
        fs::write(self.pids_path(), text)
    }

    /// # Errors
    /// Returns an error when the file exists and cannot be removed.
    pub fn forget_pids(&self) -> io::Result<()> {
        present(fs::remove_file(self.pids_path())).map(|_| ())
    }

    /// The runner and the child group, read only while the caller sees the lock held. A runner
    /// that has just started has no file yet.
    ///
    /// # Errors
    /// Returns an error when the file exists and cannot be read.
    #[cfg(unix)]
    pub fn pids(&self) -> io::Result<(Option<i32>, Option<i32>)> {
        let text = read_if_present(&self.pids_path())?.unwrap_or_default();
        let mut lines = text.lines().map(|l| l.trim().parse::<i32>().ok());
        Ok((lines.next().flatten(), lines.next().flatten()))
    }
}

/// One of the runner slots, held while a pre-run runs. `None` when all are taken.
///
/// # Errors
/// Returns an error when a lock file cannot be opened.
pub fn claim_runner_slot(store: &Path, count: usize) -> io::Result<Option<File>> {
    let dir = store.join("spec").join("runners");
    fs::create_dir_all(&dir)?;
    for index in 0..count.min(RUNNERS) {
        let slot = os::try_exclusive(&dir.join(format!("{index}.lock")))?;
        if slot.is_some() {
            return Ok(slot);
        }
    }
    Ok(None)
}

fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        fs::read_dir(path).map_or(0, |d| d.flatten().map(|e| size_of(&e.path())).sum())
    } else {
        meta.len()
    }
}

#[must_use]
pub fn disk_cap_bytes() -> u64 {
    std::env::var("CHUGUN_SPEC_DISK_GIB")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_DISK_GIB)
        << 30
}

/// Removes the oldest pre-run directories that no runner holds until the total is under `cap`.
/// The directory `keep` stays.
pub fn evict(store: &Path, keep: &Path, cap: u64) {
    let Ok(listing) = fs::read_dir(store.join("spec")) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, u64, Dir)> = listing
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let used = fs::metadata(path.join("lock")).and_then(|m| m.modified());
            Some((used.ok()?, size_of(&path), Dir { path }))
        })
        .collect();
    let mut total: u64 = dirs.iter().map(|(_, size, _)| size).sum();
    dirs.sort_by_key(|(used, _, _)| *used);
    for (_, size, dir) in dirs {
        if total <= cap {
            break;
        }
        if dir.path == keep || dir.live() {
            continue;
        }
        if fs::remove_dir_all(&dir.path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}
