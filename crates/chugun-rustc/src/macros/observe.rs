//! Turns the calls that a watch saw into reads of a record.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use chugun_action::digest::{Digest, EnvName, KeyHasher};
use chugun_action::record::{Read, SpecId};
use chugun_action::roots::{Roots, TokenPath, absolute};
use chugun_action::services::Services;
use chugun_action::snapshot::Answer;
use chugun_store::os;
use chugun_watch::{Access, Event};

/// The kind of a path: a file, a directory, or nothing.
pub(crate) const KIND: &str = "macro-stat/1:";
/// The names in a directory and the kind of each one. On Windows also the size of each file.
pub(crate) const LIST: &str = "macro-list/1:";
/// The path that the links of a path lead to.
pub(crate) const REAL: &str = "macro-real/1:";
/// The size, the mode and the time of a path.
pub(crate) const DETAILS: &str = "macro-details/1:";

/// Whether a file of this name is in a directory above the one of a path.
pub(crate) const ABOVE: &str = "macro-above/1:";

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
    /// True when the review of a dylib covers an effect. `None` for a dylib without such a review.
    pub covers: &'a dyn Fn(&Path, &str) -> Option<bool>,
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
            Access::Child => {}
            Access::Effect(what) if what == "getcwd" && scene.cwd_is_keyed => {}
            Access::Effect(what) if (scene.covers)(&event.image, what) == Some(true) => {}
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
            Access::Open(path) if is_input_of_child(&event.image, path, scene) => {}
            Access::Open(path)
            | Access::Stat(path)
            | Access::List(path)
            | Access::Resolve(path)
                if !scene.cwd_is_keyed
                    && (scene.covers)(&event.image, "").is_some()
                    && !is_inside(path, scene.cwd) =>
            {
                out.extend(above(event, path, scene)?);
            }
            Access::Open(path) | Access::Stat(path) => {
                out.push(content(path, scene)?);
                // On Windows, a program can list a directory through its open handle.
                let opens = matches!(event.access, Access::Open(_));
                if cfg!(windows) && opens && absolute(scene.cwd, path).is_dir() {
                    out.extend(listing(event, path, scene)?);
                }
                if (scene.reads_details)(&event.image) {
                    out.push(derived_read(DETAILS, path, scene)?);
                }
            }
            Access::List(path) => out.extend(listing(event, path, scene)?),
            Access::Resolve(path) => out.push(derived_read(REAL, path, scene)?),
        }
    }
    out.retain(|read| seen.insert(format!("{read:?}")));
    Ok(out)
}

/// The names in a directory. On Windows, a list also gives the size and the times of each file, and
/// a macro gets them without another call.
fn listing(event: &Event, path: &Path, scene: &Scene<'_>) -> Result<Vec<Read>, Fault> {
    let mut reads = vec![derived_read(LIST, path, scene)?];
    let full = absolute(scene.cwd, path);
    if cfg!(windows) && full.is_dir() {
        let unreadable = |_| Fault::Unreadable(full.clone());
        for entry in fs::read_dir(&full).map_err(unreadable)? {
            let name = entry.map_err(unreadable)?.file_name();
            let file = full.join(&name);
            if !(scene.unchanged)(&file) {
                return Err(Fault::Raced(file));
            }
            if (scene.reads_details)(&event.image) {
                reads.push(derived_read(DETAILS, &path.join(&name), scene)?);
            }
        }
    }
    Ok(reads)
}

/// The standard library opens the null device as the input of a child process.
pub(super) fn is_input_of_child(image: &Path, path: &Path, scene: &Scene<'_>) -> bool {
    let null = if cfg!(windows) {
        r"\\.\NUL"
    } else {
        "/dev/null"
    };
    path == Path::new(null) && (scene.covers)(image, "").is_some()
}

/// True when `path` stays in `dir` in each step.
fn is_inside(path: &Path, dir: &Path) -> bool {
    let full = absolute(dir, path);
    let Ok(rest) = full.strip_prefix(dir) else {
        return false;
    };
    let mut depth = 0u32;
    rest.components().all(|step| {
        let next = match step {
            Component::ParentDir => depth.checked_sub(1),
            _ => depth.checked_add(1),
        };
        depth = next.unwrap_or_default();
        next.is_some()
    })
}

/// A macro that looks for a file in each directory above the workspace finds other directories in
/// another worktree. When there is no such file, the read asks for the same there. Any other path
/// outside the workspace can come from the place of the worktree, so no read describes it.
fn above(event: &Event, path: &Path, scene: &Scene<'_>) -> Result<Option<Read>, Fault> {
    // Each worktree has directories above it, and the review covers what the macro asks of them.
    if scene.cwd.starts_with(path) {
        return Ok(None);
    }
    let is_above = path.parent().is_some_and(|dir| scene.cwd.starts_with(dir));
    let name = path.file_name().filter(|_| is_above);
    let read = name.map(|name| derived_read(ABOVE, &scene.cwd.join(name), scene));
    match read.transpose()? {
        Some(read) if fs::symlink_metadata(path).is_err() => Ok(Some(read)),
        _ => Err(Fault::Effect {
            image: event.image.clone(),
            what: format!("{} outside the workspace", path.display()),
        }),
    }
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
pub(super) fn content(path: &Path, scene: &Scene<'_>) -> Result<Read, Fault> {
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

pub(super) fn derived_read(kind: &str, path: &Path, scene: &Scene<'_>) -> Result<Read, Fault> {
    let full = absolute(scene.cwd, path);
    if kind != KIND && kind != ABOVE && full.exists() && !(scene.unchanged)(&full) {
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
                let facts = |e: fs::DirEntry| {
                    let kind = e.file_type()?;
                    let with_size = cfg!(windows) && kind.is_file();
                    let size = with_size.then(|| e.metadata()).transpose()?;
                    Ok((e.file_name(), kind_of(kind), size.map(|meta| meta.len())))
                };
                let mut names = entries
                    .map(|e| e.and_then(facts))
                    .collect::<io::Result<Vec<_>>>()
                    .ok()?;
                names.sort();
                for (name, kind, size) in names {
                    h.os("name", &name);
                    h.str("kind", kind);
                    if let Some(size) = size {
                        h.bytes("size", &size.to_le_bytes());
                    }
                }
            }
            Err(e) if absent(&e) => h.str("kind", "absent"),
            Err(_) => return None,
        }
    } else if let Some(path) = resolve(ABOVE) {
        let name = path.file_name()?;
        for dir in path.ancestors().skip(2) {
            match fs::symlink_metadata(dir.join(name)) {
                Ok(_) => h.str("kind", "present"),
                Err(e) if absent(&e) => {}
                Err(_) => return None,
            }
        }
    } else if let Some(path) = resolve(REAL) {
        match os::canonical(path) {
            Ok(real) => h.str("path", &roots.locate(&real).to_string()),
            Err(e) if absent(&e) => h.str("path", "absent"),
            Err(_) => return None,
        }
    } else {
        match fs::symlink_metadata(resolve(DETAILS)?) {
            Ok(meta) => {
                h.bytes("size", &meta.len().to_le_bytes());
                h.bytes("mode", &os::mode_bits(&meta).to_le_bytes());
                let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
                h.bytes("modified", &modified.as_nanos().to_le_bytes());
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
