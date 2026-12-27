//! Observes what the proc macros inside a rustc process read. On macOS and Linux, a small library
//! goes into the process (`library.rs`). On Windows, chugun follows the process as a debugger
//! (`debugger.rs`).
//!
//! A macro reaches the world only through functions that its dylib imports. So the calls are
//! complete for a dylib whose imports are all known: each one is watched or harmless.

#[cfg(all(windows, target_arch = "x86_64"))]
mod debugger;
pub mod elf;
mod imports;
#[cfg(not(all(windows, target_arch = "x86_64")))]
mod library;
pub mod pe;

use std::ffi::OsString;
use std::path::PathBuf;

#[cfg(all(windows, target_arch = "x86_64"))]
pub use debugger::Watch;
pub use elf::word;
pub use imports::unknown_import;
#[cfg(not(all(windows, target_arch = "x86_64")))]
pub use library::Watch;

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
    /// The compiler itself started a program or waited for one.
    Child,
}
