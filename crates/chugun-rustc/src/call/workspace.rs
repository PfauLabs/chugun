//! A workspace wrapper that the project `chugun.toml` declares as a known driver.
//!
//! The declaration names the script that Cargo runs, the binary that the script runs, the
//! variables and files that the driver reads besides the inputs of rustc, and the extension of
//! a side file that the driver writes next to the metadata of each crate and reads again for
//! each crate that it loads. A declaration can also ask chugun to run the script for each
//! workspace member, so that Cargo sees no workspace wrapper.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_store::os;
use serde::Deserialize;

use chugun_action::digest::{Digest, KeyHasher};
use chugun_action::error::{Context, Error, Result};
use chugun_action::files::present;
use chugun_action::snapshot::{Answer, DigestCache};

#[derive(Deserialize)]
struct ProjectFile {
    #[serde(default, rename = "workspace-wrapper")]
    wrappers: Vec<Entry>,
}

#[derive(Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    /// Cargo runs the script as the workspace wrapper.
    #[default]
    CargoWrapper,
    /// Cargo runs no workspace wrapper. chugun runs the script for each workspace member.
    ChugunRunsDriver,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Entry {
    script: PathBuf,
    binary: Option<PathBuf>,
    /// The script prints the path of the binary for `--print-driver`.
    #[serde(default)]
    binary_from_script: bool,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    files: Vec<PathBuf>,
    sidecar: Option<String>,
}

/// A wrapper that the project declared, with the key part that the declaration yields.
#[derive(Clone, Debug)]
pub struct Declared {
    pub identity: Digest,
    /// The driver binary. A dep-info file lists it by absolute path.
    pub binary: PathBuf,
    pub sidecar: Option<String>,
}

pub enum Found {
    Undeclared,
    BinaryMissing(PathBuf),
    Declared(Declared),
}

struct Project {
    base: PathBuf,
    entries: Vec<Entry>,
}

fn load(cwd: &Path) -> Result<Option<Project>> {
    let Some(file) = cwd
        .ancestors()
        .map(|d| d.join("chugun.toml"))
        .find(|p| p.is_file())
    else {
        return Ok(None);
    };
    let text = fs::read_to_string(&file).context(file.display())?;
    let parsed: ProjectFile = toml::from_str(&text).context(file.display())?;
    Ok(Some(Project {
        base: file.parent().unwrap_or(cwd).to_path_buf(),
        entries: parsed.wrappers,
    }))
}

fn resolve(base: &Path, path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => std::env::home_dir().map_or_else(|| base.join(path), |home| home.join(rest)),
        Err(_) => base.join(path),
    }
}

fn script_of(base: &Path, entry: &Entry) -> PathBuf {
    os::program_file(resolve(base, &entry.script))
}

/// The declaration for `script` in the nearest `chugun.toml` above `cwd`.
///
/// # Errors
/// Returns an error when the file cannot be read or parsed, or a declared input is unreadable.
pub fn find(script: &Path, cwd: &Path, cache: &DigestCache) -> Result<Found> {
    let Some(project) = load(cwd)? else {
        return Ok(Found::Undeclared);
    };
    let script = os::program_file(cwd.join(script));
    // A script that does not exist matches no declaration.
    let Some(wanted) = present(os::canonical(&script)).context(script.display())? else {
        return Ok(Found::Undeclared);
    };
    let entry = project
        .entries
        .iter()
        .find(|e| os::canonical(script_of(&project.base, e)).is_ok_and(|p| p == wanted));
    match entry {
        Some(entry) => declare(entry, &project.base, &wanted, cache),
        None => Ok(Found::Undeclared),
    }
}

/// The script that chugun runs in place of a workspace wrapper, when the project asks for it.
/// Cargo runs rustc for a workspace member in the workspace root, so only a call in the
/// directory of `chugun.toml` belongs to the declared workspace. A nested workspace, such as
/// the workspace of the driver itself, gets no driver.
///
/// # Errors
/// Returns an error when the file cannot be read or parsed.
pub fn chugun_runs(cwd: &Path) -> Result<Option<PathBuf>> {
    let Some(project) = load(cwd)? else {
        return Ok(None);
    };
    let same = |a: &Path, b: &Path| match (os::canonical(a), os::canonical(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same(&project.base, cwd) {
        return Ok(None);
    }
    Ok(project
        .entries
        .iter()
        .find(|e| e.mode == Mode::ChugunRunsDriver)
        .map(|e| script_of(&project.base, e)))
}

fn declare(entry: &Entry, base: &Path, script: &Path, cache: &DigestCache) -> Result<Found> {
    let binary = match (&entry.binary, entry.binary_from_script) {
        (Some(path), false) => resolve(base, path),
        (None, true) => match printed_binary(script) {
            Some(path) => path,
            None => return Ok(Found::BinaryMissing(script.to_path_buf())),
        },
        _ => {
            return Err(Error::new(
                "a workspace-wrapper entry needs either binary or binary-from-script",
            ));
        }
    };
    let resolved = present(os::canonical(&binary)).context(binary.display())?;
    let Some(binary) = resolved else {
        return Ok(Found::BinaryMissing(binary));
    };
    let mut h = KeyHasher::new("workspace-wrapper/v1");
    h.digest("script", &digest_of(script, cache)?);
    h.digest("binary", &digest_of(&binary, cache)?);
    for name in &entry.env {
        h.str("env-name", name);
        match std::env::var_os(name) {
            Some(value) => h.os("env-value", &value),
            None => h.str("env-unset", ""),
        }
    }
    for file in &entry.files {
        let path = resolve(base, file);
        h.str("file", &file.to_string_lossy());
        match cache.answer(&path) {
            Answer::Have(d) => h.digest("file-digest", &d),
            Answer::Absent => h.str("file-absent", ""),
            Answer::Refused(why) => {
                return Err(Error::new(format!(
                    "{} is refused: {}",
                    path.display(),
                    why.name()
                )));
            }
        }
    }
    h.str("sidecar", entry.sidecar.as_deref().unwrap_or(""));
    Ok(Found::Declared(Declared {
        identity: h.finish(),
        binary,
        sidecar: entry.sidecar.clone(),
    }))
}

fn printed_binary(script: &Path) -> Option<PathBuf> {
    let out = Command::new(script).arg("--print-driver").output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !text.trim().is_empty()).then(|| PathBuf::from(text.trim()))
}

fn digest_of(path: &Path, cache: &DigestCache) -> Result<Digest> {
    cache.answer(path).have(path)
}
