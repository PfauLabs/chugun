//! Turns the calls that a watch saw into reads of a record.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use chugun_action::digest::{Digest, EnvName, KeyHasher};
use chugun_action::record::{Read, SpecId};
use chugun_action::roots::{Roots, TokenPath, absolute};
use chugun_action::services::Services;
use chugun_action::snapshot::Answer;
use chugun_watch::{Access, Event};

/// The kind of a path: a file, a directory, or nothing.
pub(crate) const KIND: &str = "macro-stat/1:";
/// The names in a directory and the kind of each one.
pub(crate) const LIST: &str = "macro-list/1:";
/// The path that the links of a path lead to.
pub(crate) const REAL: &str = "macro-real/1:";
/// The size, the mode and the time of a path.
pub(crate) const DETAILS: &str = "macro-details/1:";

/// Why the calls of the macros give no reads.
#[derive(Debug)]
pub enum Fault {
    /// A call that no read can describe.
    Effect {
        image: PathBuf,
        what: String,
    },
    /// A path changed while rustc ran.
    Raced(PathBuf),
    Unreadable(PathBuf),
}

pub struct Scene<'a> {
    pub services: &'a Services,
    pub roots: &'a Roots,
    pub cwd: &'a Path,
    /// True when the key of the unit holds the working directory.
    pub cwd_is_keyed: bool,
    /// True when a file did not change since the run started.
    pub unchanged: &'a dyn Fn(&Path) -> bool,
    /// True when the code of a dylib asks for more of a file than its content and its kind.
    pub reads_details: &'a dyn Fn(&Path) -> bool,
    /// True when a dylib puts `CARGO_MANIFEST_DIR` only into paths of files that it reads.
    pub locates_only: &'a dyn Fn(&Path) -> bool,
}

/// The reads that describe `events`. A record with these reads serves only a call in which
/// each macro would get the same answers.
///
/// # Errors
/// Returns the first call that no read can describe.
pub fn reads(events: &[Event], scene: &Scene<'_>) -> Result<Vec<Read>, Fault> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for event in events {
        match &event.access {
            Access::Effect(what) if what == "getcwd" && scene.cwd_is_keyed => {}
            Access::Effect(what) => {
                return Err(Fault::Effect {
                    image: event.image.clone(),
                    what: what.clone(),
                });
            }
            // The key holds the value with a token for the working directory.
            Access::Env(name)
                if name == "CARGO_MANIFEST_DIR" && (scene.locates_only)(&event.image) => {}
            Access::Env(name) => out.push(env_read(name, scene)),
            Access::Open(path) | Access::Stat(path) => {
                out.push(content(path, scene)?);
                if (scene.reads_details)(&event.image) {
                    out.push(derived_read(DETAILS, path, scene)?);
                }
            }
            Access::List(path) => out.push(derived_read(LIST, path, scene)?),
            Access::Resolve(path) => out.push(derived_read(REAL, path, scene)?),
        }
    }
    out.retain(|read| seen.insert(format!("{read:?}")));
    Ok(out)
}

fn env_read(name: &std::ffi::OsStr, scene: &Scene<'_>) -> Read {
    let value = std::env::var_os(name);
    let name = EnvName(name.to_string_lossy().into_owned());
    let text = value.as_deref().map(|v| scene.roots.env_text(v));
    Read::Env {
        digest: scene.services.env_hasher.digest(&name, text.as_deref()),
        name,
    }
}

/// The content of a file stands also for its existence, its kind and its size.
fn content(path: &Path, scene: &Scene<'_>) -> Result<Read, Fault> {
    let full = absolute(scene.cwd, path);
    if full.is_dir() {
        return derived_read(KIND, path, scene);
    }
    let token = scene.roots.tokenize_path(path);
    match scene.services.digests.answer(&full) {
        Answer::Absent => Ok(Read::Absent { path: token }),
        Answer::Have(_) if !(scene.unchanged)(&full) => Err(Fault::Raced(full)),
        Answer::Have(digest) => Ok(Read::File {
            path: token,
            digest,
        }),
        Answer::Refused(_) => Err(Fault::Unreadable(full)),
    }
}

fn derived_read(kind: &str, path: &Path, scene: &Scene<'_>) -> Result<Read, Fault> {
    let full = absolute(scene.cwd, path);
    if kind != KIND && full.exists() && !(scene.unchanged)(&full) {
        return Err(Fault::Raced(full));
    }
    let spec = format!("{kind}{}", scene.roots.tokenize_path(path));
    let digest = digest_of(&spec, scene.roots).ok_or(Fault::Unreadable(full))?;
    Ok(Read::Derived {
        spec: SpecId(spec),
        digest,
    })
}

/// The present answer of a read that `reads` made. `None` for another spec, and when the
/// answer cannot be found out.
#[must_use]
pub fn digest_of(spec: &str, roots: &Roots) -> Option<Digest> {
    let resolve = |kind: &str| roots.resolve(&TokenPath::parse(spec.strip_prefix(kind)?));
    let mut h = KeyHasher::new(spec.split_once(':')?.0);
    let absent = |e: &io::Error| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory);
    if let Some(path) = resolve(KIND) {
        match fs::metadata(path) {
            Ok(meta) => h.str("kind", kind_of(meta.file_type())),
            Err(e) if absent(&e) => h.str("kind", "absent"),
            Err(_) => return None,
        }
    } else if let Some(path) = resolve(LIST) {
        match fs::read_dir(path) {
            Ok(entries) => {
                let mut names = entries
                    .map(|e| e.and_then(|e| Ok((e.file_name(), kind_of(e.file_type()?)))))
                    .collect::<io::Result<Vec<_>>>()
                    .ok()?;
                names.sort();
                for (name, kind) in names {
                    h.os("name", &name);
                    h.str("kind", kind);
                }
            }
            Err(e) if absent(&e) => h.str("kind", "absent"),
            Err(_) => return None,
        }
    } else if let Some(path) = resolve(REAL) {
        match fs::canonicalize(path) {
            Ok(real) => h.str("path", &roots.locate(&real).to_string()),
            Err(e) if absent(&e) => h.str("path", "absent"),
            Err(_) => return None,
        }
    } else {
        match fs::symlink_metadata(resolve(DETAILS)?) {
            Ok(meta) => {
                let numbers = [
                    meta.len(),
                    u64::from(meta.mode()),
                    meta.mtime().cast_unsigned(),
                    meta.mtime_nsec().cast_unsigned(),
                ];
                for number in numbers {
                    h.bytes("number", &number.to_le_bytes());
                }
            }
            Err(e) if absent(&e) => h.str("kind", "absent"),
            Err(_) => return None,
        }
    }
    Some(h.finish())
}

fn kind_of(kind: fs::FileType) -> &'static str {
    if kind.is_file() {
        "file"
    } else if kind.is_dir() {
        "dir"
    } else if kind.is_symlink() {
        "link"
    } else {
        "other"
    }
}
