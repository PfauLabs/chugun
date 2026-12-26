//! Incremental compilation beside the cache. A unit keeps the incremental state that Cargo asks
//! for, in a directory of its own, so chugun can tell whether a compile started without state.

mod seed;

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chugun_action::files::present;
use chugun_action::roots::absolute;

use crate::args::Unit;

/// A file in the state directory of a unit that came from the store.
const DELIVERED: &str = "delivered";

/// A file in a state directory whose last compile named no path of its worktree in a tracked
/// option. rustc drops any other state in another worktree.
const PORTABLE: &str = "portable";

/// A file in a state directory that started from the state of another worktree. It goes when a
/// compile there succeeds. A unit takes such a state once, so a state that breaks rustc cannot
/// come back.
const BORROWED: &str = "borrowed";

/// What the target directory had of the unit before this call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum History {
    Nothing,
    /// The unit came from the store, which brings no state.
    Delivered,
    Compiled,
}

/// The incremental state of one unit in one target directory.
#[derive(Clone)]
pub struct State {
    dir: PathBuf,
    history: History,
}

impl State {
    /// `None` when Cargo asks for no incremental compilation.
    #[must_use]
    pub fn of(unit: &Unit, cwd: &Path) -> Option<Self> {
        // `cargo clean -p` removes each directory here that starts with the crate name.
        let dir = absolute(cwd, unit.incremental_dir()?).join(unit.state_name());
        let history = if has_sessions(&dir) {
            History::Compiled
        } else if dir.join(DELIVERED).exists() {
            History::Delivered
        } else {
            History::Nothing
        };
        Some(Self { dir, history })
    }

    /// The unit was never compiled or delivered here, so a compile reuses nothing. Its result
    /// depends only on the inputs that the key and the record hold. Looks for state once more:
    /// call it just before the compile.
    #[must_use]
    pub fn is_first(&self) -> bool {
        self.history == History::Nothing && !self.has_sessions()
    }

    /// Removes the state, so the compile starts from nothing and chugun can publish its result.
    ///
    /// # Errors
    /// Returns an error when the directory cannot be removed.
    pub fn forget(&mut self) -> io::Result<()> {
        present(fs::remove_dir_all(&self.dir))?;
        self.history = History::Nothing;
        Ok(())
    }

    /// Goes after the arguments of the caller: rustc takes the last value.
    #[must_use]
    pub fn flag(&self) -> OsString {
        let mut flag = OsString::from("-Cincremental=");
        flag.push(&self.dir);
        flag
    }

    /// Remembers that the unit came from the store. A later compile here follows an edit.
    ///
    /// # Errors
    /// Returns an error when the mark cannot be written.
    pub fn mark_delivered(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(self.dir.join(DELIVERED), "")
    }

    /// Remembers whether another worktree can use the state.
    ///
    /// # Errors
    /// Returns an error when the mark cannot be written or removed.
    pub fn mark_portable(&self, portable: bool) -> io::Result<()> {
        let mark = self.dir.join(PORTABLE);
        if portable {
            fs::write(mark, "")
        } else {
            present(fs::remove_file(mark)).map(|_| ())
        }
    }

    /// The directory, when the unit came from the store and has no state yet. The result of a
    /// compile there is never published, so it can start from the state of another worktree.
    #[must_use]
    pub fn unseeded(&self) -> Option<&Path> {
        let ready = self.history == History::Delivered && !self.dir.join(BORROWED).exists();
        ready.then_some(&self.dir)
    }

    /// Starts the unit from the newest state in `others`, the same directory of other target
    /// directories. Returns the one that gave the state. `report` gets each error.
    pub fn seed(&self, others: Vec<PathBuf>, report: &dyn Fn(io::Error)) -> Option<PathBuf> {
        let usable =
            |other: &PathBuf| other.join(PORTABLE).exists() && !other.join(BORROWED).exists();
        let donors: Vec<PathBuf> = others.into_iter().filter(usable).collect();
        if donors.is_empty() {
            return None;
        }
        let mark = self.dir.join(BORROWED);
        // The mark comes first, so that a kill leaves no state of another worktree without it.
        if let Err(e) = fs::write(&mark, "") {
            report(e);
            return None;
        }
        let from = seed::seed(&self.dir, &donors, report);
        if !self.has_sessions()
            && let Err(e) = fs::remove_file(&mark)
        {
            report(e);
        }
        from
    }

    /// The state came from another worktree, and no compile succeeded with it yet.
    #[must_use]
    pub fn is_borrowed(&self) -> bool {
        self.dir.join(BORROWED).exists() && self.has_sessions()
    }

    /// The unit compiled, so the state is its own now.
    ///
    /// # Errors
    /// Returns an error when the mark cannot be removed.
    pub fn mark_own(&self) -> io::Result<()> {
        present(fs::remove_file(self.dir.join(BORROWED))).map(|_| ())
    }

    /// Removes what a killed call left behind.
    ///
    /// # Errors
    /// Returns an error when the files cannot be removed.
    pub fn clean(&self) -> io::Result<()> {
        seed::clean(&self.dir)
    }

    fn has_sessions(&self) -> bool {
        has_sessions(&self.dir)
    }

    /// Removes each session, so the next compile starts without state.
    ///
    /// # Errors
    /// Returns an error when a session cannot be removed.
    pub fn drop_sessions(&self) -> io::Result<()> {
        for session in seed::finished(&self.dir)? {
            present(fs::remove_dir_all(session.path))?;
        }
        Ok(())
    }
}

/// A directory that cannot be listed counts as state.
fn has_sessions(dir: &Path) -> bool {
    seed::finished(dir).map_or(true, |sessions| !sessions.is_empty())
}
