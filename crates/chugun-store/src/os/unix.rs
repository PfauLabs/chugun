use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions, Permissions, TryLockError};
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::{FileExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use rustix::fs::{CWD, RenameFlags, Timespec, Timestamps, UTIME_NOW, futimens, renameat_with};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};

use super::Stat;

impl Stat {
    /// The same for a file whose metadata is at hand, which has each answer.
    ///
    /// # Errors
    /// Returns no error on Unix.
    pub fn with(_path: &Path, meta: &Metadata) -> io::Result<Self> {
        let ns = |seconds, rest| i128::from(seconds) * 1_000_000_000 + i128::from(rest);
        Ok(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            links: meta.nlink(),
            size: meta.size(),
            modified_ns: ns(meta.mtime(), meta.mtime_nsec()),
            changed_ns: ns(meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// Unix has one form of a path.
#[must_use]
pub fn plain(path: PathBuf) -> PathBuf {
    path
}

#[must_use]
pub fn program_file(path: PathBuf) -> PathBuf {
    path
}

pub(super) fn patient(mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    step()
}

/// The string whose bytes `OsStr::as_encoded_bytes` gave. `None` for bytes that no string has.
#[must_use]
pub fn bytes_to_os(bytes: Vec<u8>) -> Option<OsString> {
    Some(OsString::from_vec(bytes))
}

/// A new file to write that nobody can open for writing again.
///
/// # Errors
/// Returns an error when the file exists or cannot be made.
pub fn create_sealed(path: &Path) -> io::Result<File> {
    create_with(path, 0o444)
}

fn create_with(path: &Path, mode: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
}

/// A new file that only this user can read.
///
/// # Errors
/// Returns an error when the file exists or cannot be made.
pub fn create_private(path: &Path) -> io::Result<File> {
    create_with(path, 0o600)
}

/// Makes the file read-only for everybody.
///
/// # Errors
/// Returns an error when the mode cannot be changed.
pub fn protect(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, Permissions::from_mode(0o444))
}

/// # Errors
/// Returns an error when the mode cannot be changed.
pub fn make_writable(path: &Path) -> io::Result<()> {
    let mode = fs::metadata(path)?.permissions().mode();
    fs::set_permissions(path, Permissions::from_mode(mode | 0o200))
}

/// # Errors
/// Returns an error when the mode cannot be changed.
pub fn allow_execute(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, Permissions::from_mode(0o755))
}

/// True when somebody can run the file.
#[must_use]
pub fn is_executable(_path: &Path, meta: &Metadata) -> bool {
    meta.permissions().mode() & 0o111 != 0
}

/// The permissions of the file, as a number that is equal only for equal permissions.
#[must_use]
pub fn mode_bits(meta: &Metadata) -> u32 {
    meta.mode()
}

/// Gives the file the time that the kernel gives to a file that somebody writes now. On Linux that
/// clock is some milliseconds behind the clock of the system. An open for writing would unpack a
/// file that the file system keeps compressed.
///
/// # Errors
/// Returns an error when the time cannot be set.
pub fn touch(path: &Path) -> io::Result<()> {
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW,
    };
    let times = Timestamps {
        last_access: now,
        last_modification: now,
    };
    Ok(futimens(File::open(path)?, &times)?)
}

/// # Errors
/// Returns an error when the time cannot be set.
pub fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    // An open for writing would unpack a file that the file system keeps compressed.
    File::open(path)?.set_modified(time)
}

/// A plain `fsync`, not `F_FULLFSYNC`: the fault model is a kill of a process, which the page cache
/// survives. `F_FULLFSYNC` costs about 5 ms on APFS.
///
/// # Errors
/// Returns an error when the data cannot be written out.
pub fn sync_file(path: &Path) -> io::Result<()> {
    Ok(rustix::fs::fsync(File::open(path)?)?)
}

/// Writes out the file, and on macOS also the cache of the drive.
///
/// # Errors
/// Returns an error when the data cannot be written out.
pub fn flush(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Writes out the names in the directory.
///
/// # Errors
/// Returns an error when they cannot be written out.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    sync_file(path)
}

/// Exchanges two files. It fails when one of them is gone.
///
/// # Errors
/// Returns an error when the files cannot be exchanged.
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    Ok(renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE)?)
}

/// The free space that this user can take on the volume of `dir`.
///
/// # Errors
/// Returns an error when the volume does not answer.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(dir)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Opens a file that one process holds and that others read meanwhile. [`lock_lease`] then makes the
/// hold.
///
/// # Errors
/// Returns an error when the file cannot be opened.
pub fn lease_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// # Errors
/// Returns an error when the lock call fails.
pub fn lock_lease(file: &File) -> io::Result<()> {
    file.lock()
}

/// Holds a file of [`lease_file`] whose holder is gone. `None` while a process holds it.
///
/// # Errors
/// Returns an error when the file cannot be opened.
pub fn take_over(path: &Path) -> io::Result<Option<File>> {
    let file = File::open(path)?;
    Ok(file.try_lock().is_ok().then_some(file))
}

/// Opens the file for one holder. The hold ends when the last process with the file closes it, so a
/// child can take it over. `None` while somebody else holds it.
///
/// # Errors
/// Returns an error when the file cannot be opened or locked.
pub fn try_exclusive(path: &Path) -> io::Result<Option<File>> {
    let file = lease_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Each program that this process starts from now on gets the file.
///
/// # Errors
/// Returns an error when the system refuses the change.
pub fn hand_down(file: &File) -> io::Result<()> {
    Ok(rustix::io::fcntl_setfd(file, rustix::io::FdFlags::empty())?)
}

/// # Errors
/// Returns an error when the system refuses the change.
pub fn lower_priority() -> io::Result<()> {
    // The lowest priority of macOS is 20, and a change to 19 would be a rise.
    if rustix::process::getpriority_process(None)? < 19 {
        rustix::process::nice(19)?;
    }
    Ok(())
}

/// The program goes on when the caller ends, and a signal for the caller does not reach it.
pub fn detach(command: &mut Command) -> &mut Command {
    command.process_group(0)
}

/// Unix has better ways to find a program that starts another one.
pub struct Offspring;

impl Offspring {
    /// # Errors
    /// Returns an error on each Unix system.
    pub fn watch() -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// # Errors
    /// Returns an error on each Unix system.
    pub fn count(&self) -> io::Result<u32> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Ends the processes of a group that [`detach`] made. `pid` is its first process.
pub fn end_group(pid: i32) {
    if let Some(pid) = Pid::from_raw(pid) {
        // Harmless: the group has already ended.
        let _ = kill_process_group(pid, Signal::TERM);
    }
}

pub fn end_process(pid: i32) {
    if let Some(pid) = Pid::from_raw(pid) {
        // Harmless: the process has already ended.
        let _ = kill_process(pid, Signal::TERM);
    }
}

/// Reads at `offset` and leaves the place of other readers alone.
///
/// # Errors
/// Returns an error when the file ends too early or cannot be read.
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    file.read_exact_at(buf, offset)
}

/// Runs the program in the place of this one. The code is the one that this process ends with.
///
/// # Errors
/// Returns an error when the program does not start.
pub fn replace_process(command: &mut Command) -> io::Result<i32> {
    Err(command.exec())
}
