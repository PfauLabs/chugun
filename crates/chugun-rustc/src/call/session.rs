use std::fmt::Display;
use std::path::{Path, PathBuf};

use crate::args::Unit;
use crate::incremental::State;
use crate::path_mode::{CwdRemap, PathMode};
use crate::toolchain::Toolchain;
use chugun_action::log::Event;
use chugun_action::roots::Roots;
use chugun_action::services::Services;

pub const CWD: &str = "CWD";
pub const CARGO_HOME: &str = "CARGO_HOME";
pub const TARGET: &str = "TARGET";
/// The profile directory of the host units, when Cargo compiles for a `--target`.
pub const HOST_TARGET: &str = "HOST_TARGET";
pub const OUT: &str = "OUT";
/// The directory that `CARGO_TARGET_TMPDIR` names for an integration test.
pub const TEST_TMP: &str = "TEST_TMP";
pub const SYSROOT: &str = "SYSROOT";
pub const DRIVER: &str = "DRIVER";

pub struct Session<'a> {
    pub services: &'a Services,
    pub unit: &'a Unit,
    pub roots: &'a Roots,
    pub toolchain: &'a Toolchain,
    pub cwd: &'a Path,
    pub cargo_home: Option<&'a Path>,
    pub out_dir: PathBuf,
    pub path_mode: PathMode,
    /// Set when the unit takes its remap flags from it, and not from `path_mode`.
    pub cwd_remap: Option<&'a CwdRemap>,
    /// Set when Cargo asks for incremental compilation.
    pub incremental: Option<State>,
    /// The extension of the side file of a declared workspace wrapper.
    pub sidecar: Option<&'a str>,
}

impl Session<'_> {
    /// Logs a step that failed after the result of the call was already right. The build goes
    /// on. The failure costs a later hit or disk space, so the user has to find it.
    pub fn note<E: Display>(&self, step: &str, done: std::result::Result<(), E>) {
        if let Err(e) = done {
            let label = self.unit.crate_name.to_string();
            let detail = format_args!("cannot {step}: {e}");
            self.services.log().event(Event::Degraded, &label, &detail);
        }
    }

    /// The same call with other roots.
    #[must_use]
    pub fn with_roots<'b>(&'b self, roots: &'b Roots) -> Session<'b> {
        Session {
            roots,
            out_dir: self.out_dir.clone(),
            incremental: self.incremental.clone(),
            ..*self
        }
    }

    /// The output directory as a path below the working directory, for a compile whose state
    /// another worktree can use. Each object file depends on the text of `--out-dir`, so with
    /// the full path rustc would compile all of them again.
    #[must_use]
    pub fn portable_out_dir(&self) -> Option<&Path> {
        self.cwd_remap.filter(|r| r.is_portable())?;
        self.out_dir.strip_prefix(self.cwd).ok()
    }

    /// The side file sits next to the metadata path of the unit, whatever the unit emits.
    #[must_use]
    pub fn sidecar_name(&self) -> Option<String> {
        Some(format!(
            "lib{}.{}",
            self.unit.executable_name(),
            self.sidecar?
        ))
    }
}

/// The directory that holds the units of one profile: the parent of `build` or `deps`.
#[must_use]
pub fn target_root(out_dir: &Path) -> Option<PathBuf> {
    out_dir
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "build" || n == "deps"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}
