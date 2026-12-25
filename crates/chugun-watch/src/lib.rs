//! Observes what the proc macros inside a rustc process read. A small library goes into the
//! process with `DYLD_INSERT_LIBRARIES` or `LD_PRELOAD`. It writes one line for each call of a
//! macro to a system function that reads or changes the world (`macos.c`, `linux.c`).
//!
//! A macro reaches the world only through functions that its dylib imports. So the lines are
//! complete for a dylib whose imports are all known: each one is watched or harmless.

pub mod elf;
mod imports;
pub mod pe;

use std::env::consts::DLL_SUFFIX;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use chugun_action::digest::Digest;
use chugun_action::hit::replace_file;
use chugun_store::os;

pub use elf::word;
pub use imports::unknown_import;

const LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/watch"));
/// The variable that names a library for the loader to put into a process.
pub const INSERT: &str = if cfg!(target_os = "macos") {
    "DYLD_INSERT_LIBRARIES"
} else {
    "LD_PRELOAD"
};
/// The part of the host after the architecture.
const SYSTEM: &str = if cfg!(target_os = "macos") {
    "apple-darwin"
} else {
    "unknown-linux-gnu"
};
static NEXT: AtomicU64 = AtomicU64::new(0);

/// One call of a macro.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Event {
    /// The dylib whose code made the call.
    pub image: PathBuf,
    pub access: Access,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Env(OsString),
    /// Opens a path for reading.
    Open(PathBuf),
    /// Asks whether a path exists and what it is.
    Stat(PathBuf),
    List(PathBuf),
    /// Asks which path the links of a path lead to.
    Resolve(PathBuf),
    /// Anything that no read can describe: a write, the clock, a new process.
    Effect(String),
}

/// The observation of one rustc process.
pub struct Watch {
    library: PathBuf,
    log: PathBuf,
    sysroot: PathBuf,
}

impl Watch {
    /// `None` when this build of chugun has no library for the rustc of `host`.
    ///
    /// # Errors
    /// Returns an error when the library or the log cannot be written.
    pub fn prepare(store: &Path, sysroot: &Path, host: &str) -> io::Result<Option<Self>> {
        let arch = std::env::consts::ARCH;
        if LIBRARY.is_empty() || host != format!("{arch}-{SYSTEM}") {
            return Ok(None);
        }
        let dir = store.join("watch");
        let name = Digest::of(LIBRARY).to_hex();
        let library = dir.join(format!("{name}{DLL_SUFFIX}"));
        // The loader of Linux splits the variable at these characters.
        if library
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|b| b" :".contains(b))
        {
            return Ok(None);
        }
        if !library.is_file() {
            fs::create_dir_all(&dir)?;
            replace_file(&library, LIBRARY).map_err(io::Error::other)?;
        }
        let logs = store.join("tmp");
        fs::create_dir_all(&logs)?;
        let log = logs.join(format!(
            "watch-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        File::create(&log)?;
        Ok(Some(Self {
            library,
            log,
            sysroot: sysroot.to_path_buf(),
        }))
    }

    /// The variables of the rustc process.
    #[must_use]
    pub fn env(&self) -> Vec<(OsString, OsString)> {
        vec![
            (INSERT.into(), self.library.clone().into()),
            ("CHUGUN_WATCH_LOG".into(), self.log.clone().into()),
            ("CHUGUN_WATCH_SYSROOT".into(), self.sysroot.clone().into()),
        ]
    }

    /// The calls of all macros, each one once. `None` when the library did not run, or when a
    /// line cannot be read.
    #[must_use]
    pub fn events(&self) -> Option<Vec<Event>> {
        parse(&fs::read(&self.log).ok()?)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Best effort: the collector removes old temp files.
        let _ = fs::remove_file(&self.log);
    }
}

fn parse(log: &[u8]) -> Option<Vec<Event>> {
    let mut lines = log.strip_suffix(b"\n")?.split(|b| *b == b'\n');
    if !lines.next()?.starts_with(b"S\t") {
        return None;
    }
    let mut events = lines.map(event).collect::<Option<Vec<_>>>()?;
    events.sort();
    events.dedup();
    Some(events)
}

fn event(line: &[u8]) -> Option<Event> {
    let mut parts = line.splitn(3, |b| *b == b'\t');
    let kind = parts.next()?;
    let mut text = || os::bytes_to_os(parts.next()?.to_vec());
    let (image, argument) = (text()?, text()?);
    let path = || PathBuf::from(&argument);
    let access = match kind {
        b"E" => Access::Env(argument.clone()),
        b"R" => Access::Open(path()),
        b"T" => Access::Stat(path()),
        b"D" => Access::List(path()),
        b"P" => Access::Resolve(path()),
        b"W" => Access::Effect(argument.to_string_lossy().into_owned()),
        _ => return None,
    };
    Some(Event {
        image: image.into(),
        access,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_without_its_first_or_last_line_is_no_observation() {
        let log = b"S\tw\t1\nE\tm\tX\nE\tm\tX\nR\tm\ta\tb\n";
        let seen = parse(log).unwrap();
        let event = |access| Event {
            image: "m".into(),
            access,
        };
        assert_eq!(
            seen,
            [
                event(Access::Env("X".into())),
                event(Access::Open("a\tb".into()))
            ]
        );
        assert_eq!(parse(&log[6..]), None, "no start");
        assert_eq!(parse(&log[..log.len() - 1]), None, "a cut line");
        assert_eq!(parse(b"S\tw\t1\nQ\tm\tx\n"), None, "an unknown kind");
        assert_eq!(parse(b""), None);
    }
}
