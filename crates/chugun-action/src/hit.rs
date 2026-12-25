use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

use rustix::fs::{Timespec, Timestamps, UTIME_NOW, futimens};

use crate::digest::{Digest, K1, K2};
use crate::error::{AtStage, Context, Error, Result, Stage};
use crate::files::present;
use crate::record::{Form, Output, Record, SpecId, Verifier};
use crate::roots::Roots;
use crate::services::Services;
use crate::snapshot::Answer;

/// Everything a lookup needs. The tool supplies the output names it expects, how to
/// recompute derived reads, and how to finish template outputs.
pub struct Lookup<'a> {
    pub services: &'a Services,
    pub roots: &'a Roots,
    pub out_dir: &'a Path,
    pub expected: &'a BTreeSet<String>,
    /// Names beyond `expected` that a record may hold.
    pub optional: &'a dyn Fn(&str) -> bool,
    pub derived: &'a dyn Fn(&SpecId) -> Option<Digest>,
    pub finish_template: &'a dyn Fn(&[u8]) -> Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// The record that was delivered.
    Hit(K2),
    Miss,
}

/// Looks for a record whose reads hold and delivers its outputs.
///
/// # Errors
/// Returns an error when delivery fails part way. The caller then runs the plain tool,
/// which overwrites any partial output.
pub fn try_hit(l: &Lookup<'_>, k1: &K1) -> Result<Probe> {
    match find(l, k1) {
        Some(record) => {
            deliver(l, &record).at(Stage::Deliver)?;
            l.services.actions.touch(&record);
            Ok(Probe::Hit(record.k2))
        }
        None => Ok(Probe::Miss),
    }
}

/// The newest record for `k1` whose reads hold, whose outputs match the expected names and
/// whose blobs are in the store. Nothing is delivered.
#[must_use]
pub fn find(l: &Lookup<'_>, k1: &K1) -> Option<Record> {
    let verifier = Verifier {
        roots: l.roots,
        cache: &l.services.digests,
        env_hasher: &l.services.env_hasher,
        derived: l.derived,
    };
    l.services
        .actions
        .candidates(k1)
        .into_iter()
        .find(|record| {
            let names: BTreeSet<String> = record.outputs.iter().map(|o| o.name.clone()).collect();
            let known = l.expected.is_subset(&names)
                && names.difference(l.expected).all(|name| (l.optional)(name));
            known && verifier.holds(&record.reads) && blobs_present(l, record)
        })
}

/// The first output byte where a fresh run differs from a cached record.
#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    pub file: String,
    pub offset: u64,
    pub what: &'static str,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "output {} differs from the cache at byte {}: {}",
            self.file, self.offset, self.what
        )
    }
}

/// Compares the fresh outputs in the output directory with the cached ones, in record order.
///
/// # Errors
/// Returns an error when a cached blob cannot be read or a template cannot expand.
pub fn first_difference(l: &Lookup<'_>, record: &Record) -> Result<Option<Difference>> {
    for output in &record.outputs {
        let cached = l.services.store.read(&output.blob.0)?;
        let cached = match output.form {
            Form::File => cached,
            Form::Template => (l.finish_template)(&cached)
                .ok_or_else(|| Error::new("template does not expand"))?,
        };
        let difference = |offset: usize, what| Difference {
            file: output.name.clone(),
            offset: offset as u64,
            what,
        };
        let path = l.out_dir.join(&output.name);
        let Some(fresh) = present(fs::read(&path)).context(path.display())? else {
            return Ok(Some(difference(0, "fresh output is missing")));
        };
        if let Some(at) = cached.iter().zip(&fresh).position(|(a, b)| a != b) {
            return Ok(Some(difference(at, "byte values differ")));
        }
        if cached.len() != fresh.len() {
            let common = cached.len().min(fresh.len());
            return Ok(Some(difference(common, "lengths differ")));
        }
    }
    Ok(None)
}

fn blobs_present(l: &Lookup<'_>, record: &Record) -> bool {
    record
        .outputs
        .iter()
        .map(|o| &o.blob)
        .chain(record.stdout_blob.iter())
        .chain(record.stderr_blob.iter())
        .all(|b| l.services.store.contains(&b.0))
}

fn deliver(l: &Lookup<'_>, record: &Record) -> Result<()> {
    for output in &record.outputs {
        place(l, output)?;
    }
    replay(l, record.stdout_blob.as_ref(), &mut std::io::stdout())?;
    replay(l, record.stderr_blob.as_ref(), &mut std::io::stderr())
}

fn place(l: &Lookup<'_>, output: &Output) -> Result<()> {
    let mut parts = Path::new(&output.name).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    ) {
        return Err(Error::new("output name is not a plain file name"));
    }
    let dest = l.out_dir.join(&output.name);
    match output.form {
        Form::File => {
            if output.keep && holds_blob(l, output, &dest) {
                return Ok(());
            }
            l.services.store.materialize(&output.blob.0, &dest)?;
            if output.executable {
                mark_executable(&dest)?;
            }
        }
        Form::Template => {
            let template = l.services.store.read(&output.blob.0)?;
            let text = (l.finish_template)(&template)
                .ok_or_else(|| Error::new("template does not expand"))?;
            replace_file(&dest, &text)?;
        }
    }
    touch(&dest)
}

/// A process killed during the write leaves a temp file, never a short file under the
/// output name. The rename also breaks a hard link that Cargo made to the old file.
///
/// # Errors
/// Returns an error when the temp file cannot be written or renamed.
pub fn replace_file(dest: &Path, bytes: &[u8]) -> Result<()> {
    let mut name = OsString::from(".");
    name.push(dest.file_name().unwrap_or_default());
    name.push(format!(".chugun{}", std::process::id()));
    let tmp = dest.with_file_name(name);
    let written = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, dest));
    if written.is_err() {
        // Best effort: the write error goes to the caller, and a leftover temp file is
        // harmless.
        let _ = fs::remove_file(&tmp);
    }
    written.context(dest.display())
}

/// True when `dest` is a plain file with the content and the execute bits of the output.
fn holds_blob(l: &Lookup<'_>, output: &Output, dest: &Path) -> bool {
    let Some(want) = Digest::from_hex(&output.blob.0.to_hex()) else {
        return false;
    };
    let Ok(meta) = fs::symlink_metadata(dest) else {
        return false;
    };
    let executable = meta.permissions().mode() & 0o111 == 0o111;
    meta.is_file()
        && executable == output.executable
        && meta.permissions().mode() & 0o200 != 0
        && l.services.digests.answer(dest) == Answer::Have(want)
}

fn mark_executable(dest: &Path) -> Result<()> {
    fs::set_permissions(dest, Permissions::from_mode(0o755)).context(dest.display())
}

/// Build tools compare mtimes of outputs with their own stamps, so a delivered file gets the current time.
/// The stamps of Cargo come from the clock of the file system, which on Linux is some milliseconds
/// behind the clock of the system. So the kernel sets this time too: with a later one, Cargo builds
/// the units that use the file again. An open for writing would unpack a file that the file system
/// keeps compressed.
pub(crate) fn touch(dest: &Path) -> Result<()> {
    let file = File::open(dest).context(dest.display())?;
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW,
    };
    let times = Timestamps {
        last_access: now,
        last_modification: now,
    };
    futimens(&file, &times)
        .map_err(io::Error::from)
        .context(dest.display())
}

fn replay(
    l: &Lookup<'_>,
    blob: Option<&crate::record::BlobKey>,
    to: &mut impl Write,
) -> Result<()> {
    let Some(blob) = blob else {
        return Ok(());
    };
    let text = l.services.store.read(&blob.0)?;
    let text = l
        .roots
        .expand_bytes(&text)
        .ok_or_else(|| Error::new("captured output does not expand"))?;
    to.write_all(&text)?;
    to.flush()?;
    Ok(())
}
