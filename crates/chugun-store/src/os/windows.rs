use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

use chugun_seccomp::windows;

pub use chugun_seccomp::windows::{Offspring, free_bytes, hand_down, lower_priority};

use super::Stat;

const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_DELETE: u32 = 0x4;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;

/// From 1601 to 1970, in the unit of the system.
const EPOCH: i128 = 116_444_736_000_000_000;

impl Stat {
    /// The same for a file whose metadata is at hand, which has only some of the answers.
    ///
    /// # Errors
    /// Returns an error when the file cannot be opened.
    pub fn with(path: &Path, meta: &Metadata) -> io::Result<Self> {
        let link = if meta.is_symlink() {
            FILE_FLAG_OPEN_REPARSE_POINT
        } else {
            0
        };
        // Without a right on the data, no other process stands in the way.
        let file = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | link)
            .open(path)?;
        let found = windows::file_info(&file)?;
        let ns = |time: i64| (i128::from(time) - EPOCH) * 100;
        let [low, high] = [found.id, found.id >> 64].map(|half| half & u128::from(u64::MAX));
        Ok(Self {
            dev: found.volume,
            ino: u64::try_from(low ^ high.rotate_left(32) & u128::from(u64::MAX)).unwrap_or(0),
            links: u64::from(found.links),
            size: found.size,
            modified_ns: ns(found.written),
            changed_ns: ns(found.changed),
        })
    }
}

/// `canonicalize` gives `\\?\C:\x`, and so does the dep-info of a nightly rustc for a library.
#[must_use]
pub fn plain(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => PathBuf::from(plain),
        _ => path,
    }
}

#[must_use]
pub fn program_file(path: PathBuf) -> PathBuf {
    let mut exe = path.clone().into_os_string();
    exe.push(".exe");
    let exe = PathBuf::from(exe);
    if exe.is_file() { exe } else { path }
}

/// A virus scanner or an indexer opens a new file for a moment, and a rename fails meanwhile.
pub(super) fn patient(mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut wait = Duration::from_millis(1);
    loop {
        let done = step();
        let blocked = done.as_ref().err().is_some_and(|e| {
            [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION]
                .map(Some)
                .contains(&e.raw_os_error())
        });
        if !blocked || wait > Duration::from_millis(64) {
            return done;
        }
        thread::sleep(wait);
        wait *= 2;
    }
}

/// The string whose bytes `OsStr::as_encoded_bytes` gave. `None` for bytes that no string has.
#[must_use]
pub fn bytes_to_os(bytes: Vec<u8>) -> Option<OsString> {
    String::from_utf8(bytes).ok().map(OsString::from)
}

/// A new file to write. The attribute that stops a write also stops a rename over the file, so it
/// is not set.
///
/// # Errors
/// Returns an error when the file exists or cannot be made.
pub fn create_sealed(path: &Path) -> io::Result<File> {
    File::create_new(path)
}

/// The directory of the user decides who can read the file.
///
/// # Errors
/// Returns an error when the file exists or cannot be made.
pub fn create_private(path: &Path) -> io::Result<File> {
    File::create_new(path)
}

/// Does nothing, see [`create_sealed`].
///
/// # Errors
/// Returns an error when the file is not there.
pub fn protect(path: &Path) -> io::Result<()> {
    make_writable(path)
}

/// # Errors
/// Returns an error when the attribute cannot be changed.
pub fn make_writable(path: &Path) -> io::Result<()> {
    windows::clear_read_only(path)
}

/// Windows has no such mode.
///
/// # Errors
/// Returns an error when the file is not there.
pub fn allow_execute(path: &Path) -> io::Result<()> {
    fs::metadata(path).map(|_| ())
}

/// The name decides.
#[must_use]
pub fn is_executable(path: &Path, _meta: &Metadata) -> bool {
    path.extension()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("exe") || kind.eq_ignore_ascii_case("dll"))
}

/// The attributes of the file, as a number that is equal only for equal attributes.
#[must_use]
pub fn mode_bits(meta: &Metadata) -> u32 {
    meta.file_attributes()
}

/// Gives the file the time that the file system gives to a file that somebody writes now. That
/// clock is some milliseconds behind the one of [`SystemTime::now`].
///
/// # Errors
/// Returns an error when the time cannot be set.
pub fn touch(path: &Path) -> io::Result<()> {
    set_modified(path, windows::file_clock())
}

/// # Errors
/// Returns an error when the time cannot be set.
pub fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    // With the right to write data, an open unpacks a compressed file.
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .open(path)?
        .set_modified(time)
}

/// # Errors
/// Returns an error when the data cannot be written out.
pub fn sync_file(path: &Path) -> io::Result<()> {
    // The system refuses a handle that cannot write.
    OpenOptions::new().write(true).open(path)?.sync_all()
}

/// The same as [`sync_file`], which covers the cache of the drive already.
///
/// # Errors
/// Returns an error when the data cannot be written out.
pub fn flush(path: &Path) -> io::Result<()> {
    sync_file(path)
}

/// Windows has no call for this. The journal of the file system keeps the names.
///
/// # Errors
/// Returns an error when the directory is not there.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    fs::metadata(path).map(|_| ())
}

/// Gives `b` the content of `a`, and `a` goes. It fails when `b` is gone. Windows can exchange two
/// files only with a name of its own beside them, and that unpacks a compressed file. So a file
/// that somebody deletes between the two steps comes back.
///
/// # Errors
/// Returns an error when the file cannot be replaced.
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    fs::symlink_metadata(b)?;
    super::replace(a, b)
}

/// Opens a file that one process holds and that others read meanwhile. Nobody can open it for writing
/// while it is open here. A lock of `File::lock` would stop the readers too.
///
/// # Errors
/// Returns an error when the file cannot be opened.
pub fn lease_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(path)
}

/// The open made the hold already.
///
/// # Errors
/// Returns an error when the file is closed.
pub fn lock_lease(file: &File) -> io::Result<()> {
    file.metadata().map(|_| ())
}

/// Holds a file of [`lease_file`] whose holder is gone. `None` while a process holds it.
///
/// # Errors
/// Returns an error when the file cannot be opened.
pub fn take_over(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(path);
    match file {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Opens the file for one holder. The hold ends when the last process with the file closes it, so a
/// child can take it over. `None` while somebody else holds it.
///
/// A lock of `File::lock` ends with the process that took it, also when a child has the file.
///
/// # Errors
/// Returns an error when the file cannot be opened.
pub fn try_exclusive(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path);
    match file {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The program goes on when the caller ends, and Ctrl-C for the caller does not reach it. It gets
/// no stream of this process: Cargo waits for the end of a pipe that a program holds.
pub fn detach(command: &mut Command) -> &mut Command {
    windows::keep_standard_handles();
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
}

/// Ends `pid` and each process that it started.
pub fn end_group(pid: i32) {
    end(pid, &["/T"]);
}

pub fn end_process(pid: i32) {
    end(pid, &[]);
}

fn end(pid: i32, more: &[&str]) {
    let mut command = Command::new("taskkill");
    command.args(["/F", "/PID", &pid.to_string()]).args(more);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    // Harmless: the process has already ended.
    let _ = command.stderr(Stdio::null()).status();
}

/// Reads at `offset`. It moves the place of the file, so each reader names its own offset.
///
/// # Errors
/// Returns an error when the file ends too early or cannot be read.
pub fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = buf.get_mut(n..).unwrap_or_default();
        offset += n as u64;
    }
    Ok(())
}

/// Runs the program in the place of this one. The code is the one that this process ends with.
///
/// # Errors
/// Returns an error when the program does not start.
pub fn replace_process(command: &mut Command) -> io::Result<i32> {
    Ok(command.status()?.code().unwrap_or(1))
}
