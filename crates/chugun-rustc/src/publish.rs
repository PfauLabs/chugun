use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::allowlist::{Allowlist, Macro};
use crate::args::{self, Emit, Opt, UnitKind};
use crate::clippy;
use crate::depinfo::{self, ChecksumFault, DepInfo};
use crate::key;
use crate::lineage::{self, Dependency, Lineage, Sources, compiled_with, is_library};
use crate::link::{LinkInput, gnu};
use crate::link_report::LinkReport;
use crate::macros::observe::{self, Fault};
use crate::macros::scan;
use crate::macros::workspace;
use crate::manifest;
use crate::path_mode::PathMode;
use crate::policy::RustcPolicy;
use crate::reach;
use crate::session::{self, Session};
use crate::toolchain::Channel;
use chugun_action::coord::Coord;
use chugun_action::digest::{Digest, EnvName, K1, K2, KeyHasher};
use chugun_action::error::{Context, Error, Result};
use chugun_action::hit;
use chugun_action::record::{
    BlobKey, Exposure, FORMAT_VERSION, Form, Output, Read, Record, Role, SpecId,
};
use chugun_action::roots::{RootName, TokenPath, absolute};
use chugun_action::run::Run;
use chugun_action::settle::{self, Unsettled};
use chugun_action::snapshot::{
    Answer, Batch, Fingerprint, Nanos, Refusal, Snapshot, Stamps, reread,
};
use chugun_action::swap;
use chugun_store::os;
use chugun_watch::{Access, Event};

pub struct Miss<'a> {
    pub allowlist: &'a Allowlist,
    pub snapshot: &'a Snapshot,
    /// Inputs that the key covers, with the digest that the key used.
    pub declared: &'a [(PathBuf, Digest)],
    pub stamps: &'a Stamps,
    pub run: &'a Run,
    pub run_start: Nanos,
    /// False when rustc could read incremental state.
    pub is_first: bool,
    /// The libraries that Cargo passed with `--extern`.
    pub dependencies: &'a [Dependency],
    /// The dynamic libraries that rustc could load. Only the stable gate uses them.
    pub dylibs: &'a BTreeSet<PathBuf>,
    /// The calls of the macros. `None` when rustc ran without a watch.
    pub watched: Option<Vec<Event>>,
    /// The report of the linker and the input of the link. Set for a linked unit.
    pub link: Option<(&'a Path, &'a LinkInput)>,
    /// The answer of the clippy configuration lookup before the run. Set for clippy calls.
    pub clippy_conf: Option<Digest>,
    /// The dep-info that rustc wrote, when `show_dep_info` replaced the file.
    pub rustc_dep_info: Option<&'a [u8]>,
}

pub enum Published {
    Yes(K2),
    Skipped(Unpublished),
}

/// A publish gate that refused the result. The build itself is fine.
#[derive(Debug)]
pub enum Unpublished {
    IncompleteCapture,
    DepInfoUnreadable,
    ChecksumAlgorithm(String),
    ChecksumMismatch(PathBuf),
    /// An input moved while rustc ran.
    Raced(PathBuf),
    FileRefused(PathBuf, Refusal),
    FileUnreadable(PathBuf),
    MacroNotAllowlisted {
        dylib: PathBuf,
        why: String,
    },
    ExternNotListed(PathBuf),
    OutputMissing(String),
    TokenSeparator,
    BuildDirLeak,
    ManifestDirMissing,
    /// A macro reads files of its package, and the package files cannot be bounded.
    PackageFilesUnbounded,
    /// A macro of class `package` that the unit loaded through a dependency may run in the
    /// unit, because the file names its crate in a form other than an invocation.
    PackageMacroNamed(PathBuf),
    /// The linker wrote no usable report of the files that it read.
    LinkReportUnreadable,
    /// A source file names a lint of the clippy `cargo` group.
    ClippyCargoLint(PathBuf),
    ClippyConfUnreadable,
    /// The driver forked, as the lints of the clippy `cargo` group do.
    ClippyForked,
    /// The platform has no sandbox that stops a fork of the driver.
    ClippyUnfenced,
    /// A diagnostic names a file that rustc wrote under the target directory.
    DiagnosticFile,
    /// The compile reused incremental state, or it follows an edit of a delivered unit.
    Edited,
    /// A macro did something that no read describes, such as a write or a look at the clock.
    MacroEffect {
        image: PathBuf,
        what: String,
    },
    /// The strip tool failed. rustc gives only a warning and keeps the file as it is.
    NotStripped,
}

impl fmt::Display for Unpublished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompleteCapture => f.write_str("captured output is incomplete"),
            Self::DepInfoUnreadable => f.write_str("dep-info is missing or unreadable"),
            Self::ChecksumAlgorithm(a) => write!(f, "unsupported checksum algorithm {a}"),
            Self::ChecksumMismatch(p) => {
                write!(f, "rustc checksum differs from ours for {}", p.display())
            }
            Self::Raced(p) => write!(f, "{} changed during the run", p.display()),
            Self::FileRefused(p, why) => write!(f, "{} cannot be read: {why}", p.display()),
            Self::FileUnreadable(p) => write!(f, "{} cannot be hashed", p.display()),
            Self::MacroNotAllowlisted { dylib, why } => write!(
                f,
                "proc macro {} is not on the allowlist: {why}",
                dylib.display()
            ),
            Self::ExternNotListed(p) => write!(
                f,
                "dep-info lists no library, so -Zbinary-dep-depinfo had no effect ({} is an extern)",
                p.display()
            ),
            Self::OutputMissing(name) => write!(f, "expected output {name} is missing"),
            Self::TokenSeparator => f.write_str("captured text holds a token separator"),
            Self::BuildDirLeak => f.write_str("an output holds a build directory path"),
            Self::ManifestDirMissing => f.write_str("CARGO_MANIFEST_DIR is not set"),
            Self::PackageFilesUnbounded => f.write_str(
                "a macro reads package files, and the package is not a registry package or a source names a path outside it",
            ),
            Self::PackageMacroNamed(p) => write!(
                f,
                "{} names a macro crate of class package, or its check cannot be made",
                p.display()
            ),
            Self::LinkReportUnreadable => {
                f.write_str("the linker wrote no usable report of its input files")
            }
            Self::ClippyCargoLint(p) => {
                write!(f, "{} names a lint of the clippy cargo group", p.display())
            }
            Self::ClippyConfUnreadable => {
                f.write_str("a clippy configuration candidate cannot be read")
            }
            Self::ClippyForked => f.write_str("the clippy driver started a subprocess"),
            Self::ClippyUnfenced => f.write_str("the platform cannot stop a fork of the driver"),
            Self::DiagnosticFile => {
                f.write_str("a diagnostic names a file under the target directory")
            }
            Self::Edited => f.write_str("an incremental compile after an edit"),
            Self::MacroEffect { image, what } => {
                write!(f, "the macro {} calls {what}", image.display())
            }
            Self::NotStripped => f.write_str("the strip tool failed"),
        }
    }
}

impl Unpublished {
    /// The policy reason for a refusal that is a decision, not a fault of the run.
    #[must_use]
    pub fn policy(&self) -> Option<RustcPolicy> {
        match self {
            Self::MacroNotAllowlisted { dylib, why } => {
                Some(RustcPolicy::ProcMacroNotAllowlisted {
                    dylib: dylib.clone(),
                    why: why.clone(),
                })
            }
            _ => None,
        }
    }

    /// The counter key for a refusal that is neither a policy decision nor a store fault.
    #[must_use]
    pub fn reason_key(&self) -> Option<String> {
        match self {
            Self::Raced(_) => Some("raced".to_owned()),
            Self::LinkReportUnreadable => Some("link-report-unreadable".to_owned()),
            Self::FileRefused(_, why) => Some(format!("refused:{}", why.name())),
            _ => None,
        }
    }
}

enum Stop {
    Skip(Unpublished),
    Fail(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Self::Fail(e)
    }
}

impl From<Unpublished> for Stop {
    fn from(u: Unpublished) -> Self {
        Self::Skip(u)
    }
}

impl From<chugun_store::StoreError> for Stop {
    fn from(e: chugun_store::StoreError) -> Self {
        Self::Fail(e.into())
    }
}

type Gate<T> = std::result::Result<T, Stop>;

/// Applies the publish gates and stores the outputs and the action record.
///
/// # Errors
/// Returns an error when a store write fails. A gate failure is `Skipped`, not an error.
pub fn publish(s: &Session<'_>, k1: &K1, m: &Miss<'_>) -> Result<Published> {
    let _store = Coord::open(&s.services.root)?.gc_shared()?;
    let roots = s.roots.clone().all_paths();
    let located = s.with_roots(&roots);
    let s = if names_own_files(s, m) { &located } else { s };
    match build_record(s, k1, m) {
        Ok(record) => {
            s.services.actions.publish(&record)?;
            share_outputs(s, &record);
            Ok(Published::Yes(record.k2))
        }
        Err(Stop::Skip(reason)) => Ok(Published::Skipped(reason)),
        Err(Stop::Fail(e)) => Err(e),
    }
}

fn build_record(s: &Session<'_>, k1: &K1, m: &Miss<'_>) -> Gate<Record> {
    let (Some(stdout), Some(stderr)) = (m.run.stdout.as_deref(), m.run.stderr.as_deref()) else {
        return Err(Unpublished::IncompleteCapture.into());
    };
    settle(m)?;
    let dep_path = s.out_dir.join(dep_info_name(s));
    let shown = fs::read(&dep_path)
        .ok()
        .and_then(|t| DepInfo::parse(&t))
        .ok_or(Unpublished::DepInfoUnreadable)?;
    let rustc_dep_info = match m.rustc_dep_info {
        Some(text) => Some(DepInfo::parse(text).ok_or(Unpublished::DepInfoUnreadable)?),
        None => None,
    };
    let dep_info = rustc_dep_info.as_ref().unwrap_or(&shown);
    let (mut reads, read_digests) = file_reads(s, m, dep_info)?;
    record_lineage(s, m, dep_info, &read_digests)?;
    if !m.is_first {
        return Err(Unpublished::Edited.into());
    }
    let linked = link_reads(s, m, &reads)?;
    let mut readers = macro_readers(s, m, dep_info, &read_digests)?;
    let manifests = manifest_macros(s, m);
    let observed = observed_reads(s, m, &manifests)?;
    reads.extend(host_dir_read(s, dep_info, linked.iter().chain(&observed)));
    reads.extend(linked);
    reads.extend(observed);
    readers.extend(manifests.into_values());
    reads.extend(twin_absence(s, dep_info));
    reads.extend(absence_facts(s, dep_info));
    reads.extend(env_facts(s, dep_info));
    reads.extend(clippy_reads(s, m, dep_info)?);
    reads.extend(sidecar_reads(s, dep_info)?);
    reads.extend(rendering_read(s, stderr));
    recheck_absent(s, &reads)?;
    if !readers.is_empty() {
        reads.extend(manifest_facts(s, &readers)?);
    }
    if s.unit.is_linked() && reports_failed_strip(stderr) {
        return Err(Unpublished::NotStripped.into());
    }
    let (mut outputs, paths) = store_outputs(s, m)?;
    let template = shown.template(s.roots).ok_or(Unpublished::TokenSeparator)?;
    if stderr.windows(11).any(|w| w == b".long-type-") {
        return Err(Unpublished::DiagnosticFile.into());
    }
    let (Some(out), Some(err)) = (
        s.roots.tokenize_bytes(stdout),
        s.roots.tokenize_bytes(stderr),
    ) else {
        return Err(Unpublished::TokenSeparator.into());
    };
    reads.extend(leak_fact(s, &paths, &[&template, &out, &err])?);
    outputs.push(Output {
        role: Role::new("dep-info"),
        exposure: Exposure::Auxiliary,
        form: Form::Template,
        name: dep_info_name(s),
        blob: BlobKey(s.services.publish_bytes(&template)?),
        size: template.len() as u64,
        executable: false,
        keep: false,
    });
    let kind = key::kind();
    Ok(Record {
        v: FORMAT_VERSION,
        k1: *k1,
        k2: Record::k2(&kind, k1, &reads)?,
        tool: s
            .toolchain
            .version_text
            .lines()
            .next()
            .unwrap_or("")
            .to_owned(),
        kind,
        label: s.unit.crate_name.to_string(),
        reads,
        outputs,
        stdout_blob: blob_of(s, &out)?,
        stderr_blob: blob_of(s, &err)?,
        created_ns: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
        group: exe_group(s),
    })
}

/// rustc names the tool in its warning. A source line in a diagnostic can hold the same text,
/// and the result then only stays out of the store.
fn reports_failed_strip(stderr: &[u8]) -> bool {
    [
        &b"rust-objcopy"[..],
        b"/usr/bin/strip",
        b"stripping debug info",
        b"`strip`",
    ]
    .iter()
    .any(|name| memchr::memmem::find(stderr, name).is_some())
}

fn settle(m: &Miss<'_>) -> Gate<()> {
    settle::settle(m.declared, m.stamps).map_err(|why| match why {
        Unsettled::Raced(path) => Unpublished::Raced(path).into(),
        Unsettled::Refused(path, why) => Unpublished::FileRefused(path, why).into(),
    })
}

fn blob_of(s: &Session<'_>, text: &[u8]) -> Result<Option<BlobKey>> {
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(BlobKey(s.services.publish_bytes(text)?)))
}

/// Gives the dep-info file the text of a plain rustc call, and returns the text that rustc wrote.
/// The full path of the output directory comes back. With `added`, chugun passed
/// `-Zbinary-dep-depinfo`, and the libraries that the flag names go. Cargo checks each listed path on every later call, so the added
/// entries make each call slower. A plain rustc call lists none of them. Each removed path is
/// a library in the sysroot, an `--extern` file or a library in a `-L dependency` directory.
/// Cargo rebuilds a unit after a change of one of these, without the entry.
/// `None` when the text is already the plain one.
///
/// # Errors
/// Returns an error when the file cannot be read or replaced. The file then holds the text
/// of rustc or the new text, never a part of one.
pub fn show_dep_info(s: &Session<'_>, added: bool) -> Result<Option<Vec<u8>>> {
    let path = s.out_dir.join(dep_info_name(s));
    let text = fs::read(&path).context(path.display())?;
    let libraries = AddedLibraries::of(s);
    let mut shown = depinfo::without_files(&text, |file| added && libraries.holds(file));
    if let Some(dir) = s.portable_out_dir() {
        shown = depinfo::with_full_out_dir(&shown, dir, &s.out_dir);
    }
    if shown == text {
        return Ok(None);
    }
    hit::replace_file(&path, &shown)?;
    Ok(Some(text))
}

struct AddedLibraries<'a> {
    cwd: &'a Path,
    sysroot: &'a Path,
    externs: BTreeSet<PathBuf>,
    dirs: BTreeSet<PathBuf>,
}

impl<'a> AddedLibraries<'a> {
    fn of(s: &Session<'a>) -> Self {
        Self {
            cwd: s.cwd,
            sysroot: &s.toolchain.sysroot,
            externs: s
                .unit
                .externs
                .iter()
                .filter_map(|e| e.path.as_deref())
                .map(|e| absolute(s.cwd, e))
                .collect(),
            dirs: s
                .unit
                .link_dirs
                .iter()
                .filter(|d| d.kind.as_deref() == Some("dependency"))
                .map(|d| absolute(s.cwd, &d.path))
                .collect(),
        }
    }

    fn holds(&self, file: &Path) -> bool {
        if !is_library(file) {
            return false;
        }
        let path = absolute(self.cwd, file);
        path.starts_with(self.sysroot)
            || self.externs.contains(&path)
            || path.parent().is_some_and(|dir| self.dirs.contains(dir))
    }
}

pub fn dep_info_name(s: &Session<'_>) -> String {
    format!("{}{}.d", s.unit.crate_name, s.unit.extra_filename)
}

/// Gates P1 to P3 and N7, then one file fact per dep-info path.
/// The digest of an input after the run. An input that the key covers keeps the digest
/// that the key used, because `settle` has already checked it after the run.
fn digest_after_run(
    batch: &mut Batch<'_>,
    declared: &HashMap<&Path, Digest>,
    path: &Path,
) -> (Answer, Option<Fingerprint>) {
    match declared.get(path) {
        Some(d) => (Answer::Have(*d), None),
        None => batch.answer_with_fingerprint(path),
    }
}

/// The `file` reads of the dep-info, and the digest of each read by absolute path.
fn file_reads(
    s: &Session<'_>,
    m: &Miss<'_>,
    info: &DepInfo,
) -> Gate<(Vec<Read>, HashMap<PathBuf, Digest>)> {
    let declared: HashMap<&Path, Digest> =
        m.declared.iter().map(|(p, d)| (p.as_path(), *d)).collect();
    let mut batch = s
        .services
        .digests
        .batch(&s.out_dir.join(dep_info_name(s)).to_string_lossy())?;
    let mut answers = HashMap::new();
    for file in info.files() {
        let path = absolute(s.cwd, file);
        let answer = digest_after_run(&mut batch, &declared, &path);
        answers.insert(path, answer);
    }
    info.check_sha256(|p| {
        let path = absolute(s.cwd, p);
        let answer = answers
            .get(&path)
            .map_or_else(|| s.services.digests.answer(&path), |(a, _)| *a);
        match answer {
            Answer::Have(d) => Some(d.to_hex()),
            Answer::Absent | Answer::Refused(_) => None,
        }
    })
    .map_err(|fault| match fault {
        ChecksumFault::Algorithm(a) => Unpublished::ChecksumAlgorithm(a),
        ChecksumFault::Unreadable(p) => Unpublished::FileUnreadable(p),
        ChecksumFault::Mismatch(p) => Unpublished::ChecksumMismatch(p),
    })?;
    let mut reads = Vec::new();
    let mut digests = HashMap::new();
    let known = LazyCell::new(|| compiled_with(m.dependencies, &Lineage::new(s.services)));
    for file in info.files() {
        let path = absolute(s.cwd, file);
        let (answer, after) = answers
            .get(&path)
            .copied()
            .unwrap_or_else(|| digest_after_run(&mut batch, &declared, &path));
        let unchanged = match after {
            Some(after) => m.snapshot.unchanged_at(&path, after, m.run_start),
            None => m.snapshot.unchanged(&path, m.run_start),
        };
        if !unchanged && !only_linked(m, &path, answer, &known) {
            return Err(Unpublished::Raced(path).into());
        }
        let digest = match answer {
            Answer::Have(d) => d,
            Answer::Absent => return Err(Unpublished::Raced(path).into()),
            Answer::Refused(why) => return Err(Unpublished::FileRefused(path, why).into()),
        };
        reads.push(Read::File {
            path: s.roots.tokenize_path(file),
            digest,
        });
        digests.insert(path, digest);
    }
    batch.save();
    Ok((reads, digests))
}

/// rustc links the metadata of an incremental compile into the state directory when the compile
/// ends. Cargo has started the dependents by then, so the `ctime` of the file moves while they
/// run. The digest from before the run shows that the content stayed.
fn only_linked(
    m: &Miss<'_>,
    path: &Path,
    after: Answer,
    known: &HashMap<String, Vec<Digest>>,
) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    let before = name.and_then(|name| known.get(name));
    let Answer::Have(digest) = after else {
        return false;
    };
    is_library(path)
        && before.is_some_and(|digests| digests.contains(&digest))
        && Fingerprint::of(path).is_ok_and(|fp| m.snapshot.kept_its_data(path, fp, m.run_start))
}

/// Keeps what the libraries of this run were compiled from. It comes before the gates that can
/// refuse the result, because each dependent needs it, also when this unit stays out of the
/// store.
fn record_lineage(
    s: &Session<'_>,
    m: &Miss<'_>,
    info: &DepInfo,
    read_digests: &HashMap<PathBuf, Digest>,
) -> Gate<()> {
    let sources: Vec<(PathBuf, Digest)> = info
        .files()
        .iter()
        .filter(|f| !is_library(f))
        .map(|f| absolute(s.cwd, f))
        .filter_map(|f| read_digests.get(&f).map(|d| (f, *d)))
        .collect();
    let sources = Sources(sources);
    let lineage = Lineage::new(s.services);
    for (_, name) in s.unit.output_names() {
        let path = s.out_dir.join(name);
        if !is_library(&path) {
            continue;
        }
        if let Answer::Have(digest) = s.services.digests.answer(&path) {
            lineage
                .record_dependencies(&digest, m.dependencies)
                .and_then(|()| lineage.record_sources(&digest, &sources))
                .map_err(Error::from)?;
        }
    }
    Ok(())
}

/// Every file that the linker opened is a `file` read, and every path that it probed without
/// finding a file is an `absent` read. A path that the dep-info already lists stays one read.
/// The object files in the output directory are the objects of this run. They and the files that
/// rustc made for the link derive from the sources, the libraries and the flags, which the key and
/// the other reads hold.
fn link_reads(s: &Session<'_>, m: &Miss<'_>, listed: &[Read]) -> Gate<Vec<Read>> {
    let Some((file, link)) = m.link else {
        return Ok(Vec::new());
    };
    let report = fs::read(file)
        .ok()
        .and_then(|bytes| LinkReport::parse(&bytes, link.linkers))
        .ok_or(Unpublished::LinkReportUnreadable)?;
    let listed: BTreeSet<TokenPath> = listed
        .iter()
        .filter_map(|r| match r {
            Read::File { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    let part_of_this_run = |p: &Path| {
        let is_object = p.extension().is_some_and(|e| e == "o") && p.starts_with(&s.out_dir);
        is_object || p.ancestors().skip(1).any(was_scratch)
    };
    let mut inputs: BTreeSet<PathBuf> = report
        .inputs
        .iter()
        .map(|p| absolute(s.cwd, p))
        .filter(|p| !part_of_this_run(p))
        .collect();
    // A library that the search passed over decides the link as much as one that is not there.
    let search: Vec<PathBuf> = link.search.iter().map(|d| absolute(s.cwd, d)).collect();
    let (passed, unfound): (Vec<PathBuf>, Vec<PathBuf>) = gnu::probes(&inputs, &search)
        .into_iter()
        .partition(|p| p.exists());
    inputs.extend(passed);
    let mut reads = Vec::new();
    for path in &inputs {
        let token = s.roots.tokenize_path(path);
        if listed.contains(&token) {
            continue;
        }
        if !m.snapshot.unchanged(path, m.run_start) {
            return Err(Unpublished::Raced(path.clone()).into());
        }
        match s.services.digests.answer(path) {
            Answer::Have(digest) => reads.push(Read::File {
                path: token,
                digest,
            }),
            Answer::Absent => return Err(Unpublished::Raced(path.clone()).into()),
            Answer::Refused(why) => return Err(Unpublished::FileRefused(path.clone(), why).into()),
        }
    }
    let missing: BTreeSet<PathBuf> = report
        .not_found
        .iter()
        .map(|p| absolute(s.cwd, p))
        .chain(unfound)
        .filter(|p| !inputs.contains(p))
        .collect();
    for path in missing {
        match s.services.digests.answer(&path) {
            Answer::Absent => reads.push(Read::Absent {
                path: s.roots.tokenize_path(&path),
            }),
            Answer::Have(_) => return Err(Unpublished::Raced(path).into()),
            Answer::Refused(why) => return Err(Unpublished::FileRefused(path, why).into()),
        }
    }
    Ok(reads)
}

/// True for a directory that rustc made for one link. It has the name `rustc` with some random
/// characters, and rustc deletes it at the end. Older versions put it into the directory for
/// temporary files, and later ones into the output directory.
fn was_scratch(dir: &Path) -> bool {
    let name = dir.file_name().unwrap_or_default().as_encoded_bytes();
    name.len() > 5 && name.starts_with(b"rustc") && !dir.exists()
}

/// True when a watch sees each read of the macro.
fn observable(lineage: &Lineage, dylib: &Path, digest: &Digest) -> bool {
    lineage.remember(digest, "imports", || {
        chugun_watch::unknown_import(dylib).is_none()
    })
}

/// The macros of class `manifest` that read `CARGO_MANIFEST_DIR` in this run, each with its
/// projection spec. The review of such a macro bounds what reaches the output, so the record
/// holds the projection in place of the path and the bytes of the manifest.
fn manifest_macros(s: &Session<'_>, m: &Miss<'_>) -> BTreeMap<PathBuf, String> {
    let events = m.watched.as_deref().unwrap_or_default();
    let images: BTreeSet<&PathBuf> = events
        .iter()
        .filter(|e| s.path_mode == PathMode::Remapped && e.access == manifest_dir_read())
        .map(|e| &e.image)
        .collect();
    let reader = |image: &Path| {
        let digest = s.services.digests.answer(image).have(image).ok()?;
        let attested = m.allowlist.attest(&Macro {
            dylib: image,
            digest,
            cwd: s.cwd,
            lineage: &Lineage::new(s.services),
        });
        attested.ok()?.reader.filter(|r| r != manifest::PACKAGE)
    };
    images
        .into_iter()
        .filter_map(|image| Some((image.clone(), reader(image)?)))
        .collect()
}

fn manifest_dir_read() -> Access {
    Access::Env("CARGO_MANIFEST_DIR".into())
}

/// The reads that the macros of this run made. A macro that did nothing in this unit has none,
/// whatever its code could do. What a macro in `manifests` read of the manifest has no read
/// here, because the projection stands for it.
fn observed_reads(
    s: &Session<'_>,
    m: &Miss<'_>,
    manifests: &BTreeMap<PathBuf, String>,
) -> Gate<Vec<Read>> {
    let Some(events) = &m.watched else {
        return Ok(Vec::new());
    };
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map(|d| Path::new(&d).join("Cargo.toml"));
    let is_projected = |event: &Event| match &event.access {
        access @ Access::Env(_) => *access == manifest_dir_read(),
        Access::Open(path) | Access::Stat(path) => Some(path) == manifest.as_ref(),
        _ => false,
    };
    let (projected, events): (Vec<Event>, Vec<Event>) = events
        .iter()
        .cloned()
        .partition(|e| manifests.contains_key(&e.image) && is_projected(e));
    if let Some(manifest) = manifest.filter(|_| !projected.is_empty())
        && !m.snapshot.unchanged(&manifest, m.run_start)
    {
        return Err(Unpublished::Raced(manifest).into());
    }
    let lineage = Lineage::new(s.services);
    let scene = observe::Scene {
        services: s.services,
        roots: s.roots,
        cwd: s.cwd,
        cwd_is_keyed: s.path_mode == PathMode::Pinned,
        unchanged: &|path| m.snapshot.unchanged(path, m.run_start),
        reads_details: &|image| {
            if covered_effects(s, m.allowlist, image).is_some() {
                return false;
            }
            let digest = s.services.digests.answer(image);
            let Answer::Have(digest) = digest else {
                return true;
            };
            lineage.remember(&digest, "details", || {
                scan::reads_details(&digest, &lineage)
            })
        },
        locates_only: &|image| {
            s.path_mode == PathMode::Remapped && moves_paths(s) && locates(s, m, image)
        },
        covers: &|image, effect| {
            let names = covered_effects(s, m.allowlist, image)?;
            let is_listed = names.iter().any(|name| name == effect);
            Some(is_listed && (effect != "getcwd" || moves_paths(s)))
        },
    };
    let mut reads = observe::reads(&events, &scene).map_err(unpublished)?;
    let asks_cargo = |image: &&Path| {
        as_macro(s, image, |found| m.allowlist.finds_workspace(found)).unwrap_or(false)
    };
    let images: BTreeSet<&Path> = events.iter().map(|e| e.image.as_path()).collect();
    for image in images.into_iter().filter(asks_cargo) {
        reads.extend(workspace::reads(image, &events, &scene).map_err(unpublished)?);
    }
    Ok(reads)
}

fn unpublished(fault: Fault) -> Unpublished {
    match fault {
        Fault::Effect { image, what } => Unpublished::MacroEffect { image, what },
        Fault::Raced(path) => Unpublished::Raced(path),
        Fault::Unreadable(path) => Unpublished::FileUnreadable(path),
    }
}

/// True when the macro is reviewed to use `CARGO_MANIFEST_DIR` only for paths of files that it
/// reads and names to rustc.
fn locates(s: &Session<'_>, m: &Miss<'_>, image: &Path) -> bool {
    as_macro(s, image, |found| m.allowlist.locates(found)).unwrap_or(false)
}

/// What `ask` says about the dylib at `image`. `None` when the dylib cannot be read.
fn as_macro<T>(s: &Session<'_>, image: &Path, ask: impl FnOnce(&Macro<'_>) -> T) -> Option<T> {
    let Answer::Have(digest) = s.services.digests.answer(image) else {
        return None;
    };
    Some(ask(&Macro {
        dylib: image,
        digest,
        cwd: s.cwd,
        lineage: &Lineage::new(s.services),
    }))
}

/// True when the record names an absolute path below the working directory by its place there. If
/// not, another worktree would check the files of this one.
fn moves_paths(s: &Session<'_>) -> bool {
    s.roots.tokenize_path(s.cwd) == s.roots.locate(s.cwd)
}

/// What the review of a macro of class `watched` covers.
pub(crate) fn covered_effects<'a>(
    s: &Session<'_>,
    allowlist: &'a Allowlist,
    image: &Path,
) -> Option<&'a [String]> {
    as_macro(s, image, |found| allowlist.covered_effects(found)).flatten()
}

/// True when each absolute path below the working directory comes from `CARGO_MANIFEST_DIR`, or
/// from the working directory that a macro of class `watched` asked for, so the same source names another file in another worktree. A reviewed macro makes such a path,
/// and clippy does for its configuration file. A literal path in a source names the
/// same file in each worktree, and then the unit keeps its paths.
fn names_own_files(s: &Session<'_>, m: &Miss<'_>) -> bool {
    if s.path_mode != PathMode::Remapped {
        return false;
    }
    let reads_dir = |e: &&Event| match &e.access {
        Access::Effect(what) => {
            what == "getcwd" && covered_effects(s, m.allowlist, &e.image).is_some()
        }
        access => *access == manifest_dir_read(),
    };
    let events = m.watched.as_deref().unwrap_or_default();
    let images: BTreeSet<&PathBuf> = events.iter().filter(reads_dir).map(|e| &e.image).collect();
    let manifests = manifest_macros(s, m);
    let is_reviewed = |image: &&PathBuf| manifests.contains_key(*image) || locates(s, m, image);
    if !images.iter().all(is_reviewed) {
        return false;
    }
    let Some(info) = fs::read(s.out_dir.join(dep_info_name(s)))
        .ok()
        .and_then(|text| DepInfo::parse(&text))
    else {
        return false;
    };
    let names_conf = m.clippy_conf.is_some() && info.files().iter().any(|f| clippy::is_conf(f));
    if images.is_empty() && !names_conf {
        return false;
    }
    let cwd = [RootName::new(session::CWD)];
    info.files().iter().filter(|f| !is_library(f)).all(|file| {
        fs::read(absolute(s.cwd, file)).is_ok_and(|text| !s.roots.contains_root_text(&text, &cwd))
    })
}

/// With the dep-info proof, the loaded dynamic libraries are the proc macros that ran. On
/// stable, each dynamic library that rustc could load counts as one. Each must pass the
/// allowlist, or the result stays out of the store.
/// A dep-info with no library file at all shows that `-Zbinary-dep-depinfo` had no effect.
/// An `--extern` file that rustc never loaded is not listed. It stays a key input.
fn macro_readers(
    s: &Session<'_>,
    m: &Miss<'_>,
    info: &DepInfo,
    read_digests: &HashMap<PathBuf, Digest>,
) -> Gate<BTreeSet<String>> {
    let mut readers = BTreeSet::new();
    let mut listed: BTreeSet<PathBuf> = info.files().iter().map(|f| absolute(s.cwd, f)).collect();
    let mut digests: Cow<'_, HashMap<PathBuf, Digest>> = Cow::Borrowed(read_digests);
    if s.toolchain.channel == Channel::Stable {
        listed.extend(m.dylibs.iter().cloned());
        let loadable = m.declared.iter().filter(|(p, _)| is_library(p)).cloned();
        listed.extend(loadable.clone().map(|(path, _)| path));
        digests.to_mut().extend(loadable);
    }
    let lineage = Lineage::new(s.services);
    let lists_libraries = listed.iter().any(|p| is_library(p));
    if !lists_libraries && let Some(ext) = s.unit.externs.iter().find_map(|e| e.path.as_ref()) {
        return Err(Unpublished::ExternNotListed(absolute(s.cwd, ext)).into());
    }
    for dylib in listed
        .iter()
        .filter(|p| lineage::is_dylib(p) && !p.starts_with(&s.toolchain.sysroot))
    {
        let Some(digest) = digests.get(dylib).copied() else {
            return Err(Unpublished::FileUnreadable(dylib.clone()).into());
        };
        if m.watched.is_some() && observable(&lineage, dylib, &digest) {
            continue;
        }
        let loaded = Macro {
            dylib,
            digest,
            cwd: s.cwd,
            lineage: &lineage,
        };
        if m.watched.is_some() && m.allowlist.covered_effects(&loaded).is_some() {
            continue;
        }
        match m.allowlist.attest(&loaded) {
            Ok(attested) if attested.reader.as_deref() == Some(manifest::PACKAGE) => {
                let direct = s.unit.externs.iter().any(|e| {
                    e.path
                        .as_ref()
                        .is_some_and(|p| absolute(s.cwd, p) == *dylib)
                });
                if direct {
                    readers.insert(manifest::PACKAGE.to_owned());
                } else {
                    let digest = |p: &Path| digests.get(p).copied();
                    reach::unreachable(
                        s.cwd,
                        &s.toolchain.sysroot,
                        &listed,
                        dylib,
                        s.services,
                        digest,
                    )
                    .map_err(Unpublished::PackageMacroNamed)?;
                }
            }
            Ok(attested) => readers.extend(attested.reader),
            Err(why) => {
                return Err(Unpublished::MacroNotAllowlisted {
                    dylib: dylib.clone(),
                    why: why.to_string(),
                }
                .into());
            }
        }
    }
    Ok(readers)
}

/// Rustc fails when two files of one crate match in two search directories. A copy of a
/// loaded library under the same name in another search directory must therefore be absent.
fn twin_absence(s: &Session<'_>, info: &DepInfo) -> Option<Read> {
    if s.toolchain.channel == Channel::Stable {
        return None;
    }
    let files: BTreeSet<_> = info
        .files()
        .iter()
        .filter(|file| is_library(file))
        .map(|file| s.roots.tokenize_path(file))
        .collect();
    let dirs: BTreeSet<_> = s
        .unit
        .link_dirs
        .iter()
        .filter(|d| d.is_rust_search_dir())
        .map(|d| s.roots.tokenize_path(&d.path))
        .collect();
    (!files.is_empty() && !dirs.is_empty()).then(|| Read::Unique {
        files: files.into_iter().collect(),
        dirs: dirs.into_iter().collect(),
    })
}

/// Class 13: a module file `n.rs` can be shadowed by a new `n/mod.rs`, and the reverse.
fn absence_facts(s: &Session<'_>, info: &DepInfo) -> Vec<Read> {
    let root = absolute(s.cwd, &s.unit.input);
    let mut facts = BTreeSet::new();
    for file in info.files() {
        let path = absolute(s.cwd, file);
        if path == root || path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        if let Some(other) = module_complement(file) {
            facts.insert(s.roots.tokenize_path(&other));
        }
    }
    facts
        .into_iter()
        .map(|path| Read::Absent { path })
        .collect()
}

fn module_complement(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    if name == "mod.rs" {
        let dir = path.parent()?;
        return Some(dir.with_extension("rs"));
    }
    Some(path.with_extension("").join("mod.rs"))
}

fn env_facts(s: &Session<'_>, info: &DepInfo) -> Vec<Read> {
    let names: BTreeSet<&str> = info.env_names().collect();
    names
        .into_iter()
        .map(|name| {
            let name = EnvName(name.to_owned());
            let value = std::env::var_os(&name.0);
            let text = value.as_deref().map(|v| s.roots.env_text(v));
            Read::Env {
                digest: s.services.env_hasher.digest(&name, text.as_deref()),
                name,
            }
        })
        .collect()
}

fn manifest_facts(s: &Session<'_>, readers: &BTreeSet<String>) -> Gate<Vec<Read>> {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR").ok_or(Unpublished::ManifestDirMissing)?;
    Ok(manifest::choose(readers, Path::new(&dir), s.cargo_home)
        .ok_or(Unpublished::PackageFilesUnbounded)?
        .into_iter()
        .map(|(spec, digest)| Read::Derived {
            spec: SpecId(spec),
            digest,
        })
        .collect())
}

/// The rlib, the macro and the executable of this run become clones of their blobs, so the worktree and
/// the store hold one copy. A failure leaves the plain file, which is still correct.
fn share_outputs(s: &Session<'_>, record: &Record) {
    for output in &record.outputs {
        if matches!(output.role.as_str(), "rlib" | "exe" | "macro") {
            let dest = s.out_dir.join(&output.name);
            let shared = swap::adopt(&s.services.store, &output.blob.0, &dest);
            s.note("share the output with the store", shared);
        }
    }
}

type Stored = (Vec<Output>, Vec<PathBuf>);

fn store_outputs(s: &Session<'_>, m: &Miss<'_>) -> Gate<Stored> {
    let mut outputs = Vec::new();
    let mut paths = Vec::new();
    let mut names: Vec<(Role, Exposure, String)> = Vec::new();
    for (emit, name) in s.unit.output_names() {
        match emit {
            Emit::DepInfo => {}
            Emit::Link if s.unit.is_executable() => {
                names.push((Role::new("exe"), Exposure::Implementation, name));
            }
            Emit::Link if s.unit.kind == UnitKind::ProcMacro => {
                names.push((Role::new("macro"), Exposure::Interface, name));
            }
            Emit::Link => names.push((Role::new("rlib"), rlib_exposure(s), name)),
            Emit::Metadata => names.push((Role::new("rmeta"), Exposure::Interface, name)),
        }
    }
    names.extend(companions(s, m).into_iter().map(|name| {
        let role = if Path::new(&name)
            .extension()
            .is_some_and(|kind| kind == "pdb")
        {
            Role::VARIES
        } else {
            "obj"
        };
        (Role::new(role), Exposure::Auxiliary, name)
    }));
    names.extend(sidecar_name(s, m).map(|n| (Role::new("sidecar"), Exposure::Interface, n)));
    for (role, exposure, name) in names {
        let path = s.out_dir.join(&name);
        if !path.is_file() {
            return Err(Unpublished::OutputMissing(name).into());
        }
        let varies = role.as_str() == Role::VARIES;
        let key = s.services.store.publish(&path)?;
        let meta = fs::metadata(&path).context(path.display())?;
        outputs.push(Output {
            role,
            exposure,
            form: Form::File,
            name,
            blob: BlobKey(key),
            size: meta.len(),
            executable: s.unit.is_linked() && os::is_executable(&path, &meta),
            keep: s.unit.is_executable(),
        });
        if !varies {
            paths.push(path);
        }
    }
    Ok((outputs, paths))
}

/// With `-C split-debuginfo=unpacked`, rustc leaves the object files of the executable next to
/// it, and the debug map of the executable names them. MSVC leaves files too. Only a file that this
/// run wrote counts, so an object of an earlier build with another content hash stays out.
fn companions(s: &Session<'_>, m: &Miss<'_>) -> Vec<String> {
    if !s.unit.is_linked() {
        return Vec::new();
    }
    let Ok(listing) = fs::read_dir(&s.out_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = listing
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let fresh = Fingerprint::of(&e.path()).ok()?.ctime_ns() >= m.run_start.0;
            (s.unit.is_companion(&name) && fresh).then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// The identity that later records of the same executable replace: the package, the target
/// name, the kind of target, and the profile directory.
fn exe_group(s: &Session<'_>) -> Option<String> {
    let UnitKind::Executable { harness } = s.unit.kind else {
        return None;
    };
    let package = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    let source_dir = s
        .unit
        .input
        .parent()
        .and_then(Path::file_name)
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let profile = s
        .roots
        .root(&RootName::new(session::TARGET))
        .and_then(Path::file_name)
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let kind = if harness { "test" } else { "bin" };
    Some(format!(
        "{package}/{}/{kind}:{source_dir}/{profile}",
        s.unit.crate_name
    ))
}

/// An rlib carries the metadata that dependents read unless rustc keeps it in a separate file.
fn rlib_exposure(s: &Session<'_>) -> Exposure {
    if s.unit.keeps_metadata_separate() {
        Exposure::Implementation
    } else {
        Exposure::Interface
    }
}

/// A proc macro that Cargo passes from the directory of the host units is another copy in each
/// worktree. Each other path in that directory comes from a literal or from the environment and
/// names one file, so the record keeps the directory. The dep-info template replaces text, so a
/// path that only starts with the same text counts too.
fn host_dir_read<'a>(
    s: &Session<'_>,
    info: &DepInfo,
    mut others: impl Iterator<Item = &'a Read>,
) -> Option<Read> {
    let host = RootName::new(session::HOST_TARGET);
    let root = s.roots.root(&host)?;
    let names = [host];
    let libraries = AddedLibraries::of(s);
    // On stable, rustc lists no library that it loaded, so each library in dep-info is a literal.
    let lists_libraries = s.toolchain.channel != Channel::Stable;
    let is_literal = |file: &&PathBuf| {
        let path = absolute(s.cwd, file);
        let text = path.as_os_str().as_encoded_bytes();
        let is_below = path.starts_with(root);
        // A unit of the target loads no rlib and no rmeta of the host.
        let is_macro =
            lists_libraries && is_below && lineage::is_dylib(file) && libraries.holds(file);
        !is_macro && (is_below || s.roots.contains_root_text(text, &names))
    };
    let token = format!("${}", session::HOST_TARGET);
    let in_other = others.any(|read| match read {
        Read::File { path, .. } | Read::Absent { path } => path.to_string().starts_with(&token),
        Read::Derived { spec, .. } => spec.0.contains(&token),
        Read::Env { .. } | Read::Roots { .. } | Read::Unique { .. } => false,
    });
    (in_other || info.files().iter().find(is_literal).is_some()).then(|| Read::Roots {
        digest: s.roots.digest_of(&names),
        names: names.to_vec(),
    })
}

/// Class 6.4, post-run part: a root that K1 does not pin must not sit in the artifact
/// unless the record pins it too. With a remapped working directory, the key does not pin it,
/// so its path in an output (for example from `env!("CARGO_MANIFEST_DIR")`) pins the record.
/// `texts` are the tokenized text outputs. A PDB file always names the object files of its link, and
/// only a debugger reads it, so a path there pins nothing.
fn leak_fact(s: &Session<'_>, paths: &[PathBuf], texts: &[&[u8]]) -> Gate<Option<Read>> {
    let floating = [RootName::new(session::TARGET), RootName::new(session::OUT)];
    let host = [RootName::new(session::HOST_TARGET)];
    let test_tmp = [RootName::new(session::TEST_TMP)];
    let cwd = [RootName::new(session::CWD)];
    let remapped = s.path_mode == PathMode::Remapped;
    let mut pinned = Vec::new();
    let (mut in_target, mut in_host, mut in_test_tmp, mut in_cwd) = (false, false, false, false);
    for path in paths {
        let bytes = fs::read(path).context(path.display())?;
        in_target |= s.roots.contains_root_text(&bytes, &floating);
        in_host |= s.roots.contains_root_text(&bytes, &host);
        in_test_tmp |= s.roots.contains_root_text(&bytes, &test_tmp);
        in_cwd |= remapped && s.roots.contains_root_text(&bytes, &cwd);
    }
    in_test_tmp |= texts
        .iter()
        .any(|t| s.roots.contains_root_text(t, &test_tmp));
    in_cwd |= remapped && texts.iter().any(|t| s.roots.contains_root_text(t, &cwd));
    if in_target {
        let target = RootName::new(session::TARGET);
        if s.roots.root(&target).is_none() {
            return Err(Unpublished::BuildDirLeak.into());
        }
        pinned.push(target);
    }
    if in_host {
        pinned.extend(host);
    }
    if in_test_tmp {
        pinned.extend(test_tmp);
    }
    if in_cwd {
        pinned.extend(cwd);
    }
    Ok((!pinned.is_empty()).then(|| Read::Roots {
        digest: s.roots.digest_of(&pinned),
        names: pinned,
    }))
}

/// The reads that only a clippy call has. The configuration lookup is a derived read, so a
/// record serves a worktree where the lookup answers the same way. A source that names a lint
/// of the `cargo` group stays out of the store: that group reads manifests that no read covers.
fn clippy_reads(s: &Session<'_>, m: &Miss<'_>, info: &DepInfo) -> Gate<Vec<Read>> {
    let Some(before) = m.clippy_conf else {
        return Ok(Vec::new());
    };
    for file in info
        .files()
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "rs"))
    {
        let path = absolute(s.cwd, file);
        let text = fs::read(&path).map_err(|_| Unpublished::FileUnreadable(path.clone()))?;
        if clippy::source_names_cargo_lint(&String::from_utf8_lossy(&text)) {
            return Err(Unpublished::ClippyCargoLint(path).into());
        }
    }
    let after = clippy::conf_digest(&clippy::start_dir(s.cwd), &s.services.digests)
        .ok_or(Unpublished::ClippyConfUnreadable)?;
    if after != before {
        return Err(Unpublished::Raced(PathBuf::from("clippy.toml")).into());
    }
    Ok(vec![Read::Derived {
        spec: SpecId(clippy::CONF_SPEC.to_owned()),
        digest: after,
    }])
}

pub const RENDERING_SPEC: &str = "rustc-rendering/v1";

/// The key leaves out the options that shape only rendered diagnostics. A record whose stderr
/// holds a diagnostic replays the text of those options, so it reads them. A record with only
/// artifact notices serves every rendering.
fn rendering_read(s: &Session<'_>, stderr: &[u8]) -> Option<Read> {
    let notice =
        |line: &[u8]| line.is_empty() || line.starts_with(b"{\"$message_type\":\"artifact\"");
    if stderr.split(|&b| b == b'\n').all(notice) {
        return None;
    }
    Some(Read::Derived {
        spec: SpecId(RENDERING_SPEC.to_owned()),
        digest: rendering_digest(&s.unit.opts),
    })
}

#[must_use]
pub fn rendering_digest(opts: &[Opt]) -> Digest {
    let mut h = KeyHasher::new("rustc-rendering/v1");
    for opt in args::split_rendering(opts).rendering {
        h.str("flag", &opt.flag);
        h.os("value", opt.value.as_deref().unwrap_or_default());
    }
    h.finish()
}

/// The side file of a declared wrapper sits next to the metadata path of the unit. A file that
/// an earlier run left there is not an output of this run.
fn sidecar_name(s: &Session<'_>, m: &Miss<'_>) -> Option<String> {
    let name = s.sidecar_name()?;
    let fresh = Fingerprint::of(&s.out_dir.join(&name)).ok()?.ctime_ns() >= m.run_start.0;
    fresh.then_some(name)
}

/// The driver reads the side file of every crate that it loads. Each one is a `file` read,
/// or an `absent` read when the crate was compiled without the driver. The libraries of the
/// sysroot never have one.
fn sidecar_reads(s: &Session<'_>, info: &DepInfo) -> Gate<Vec<Read>> {
    let Some(ext) = s.sidecar else {
        return Ok(Vec::new());
    };
    let libraries: BTreeSet<PathBuf> = info
        .files()
        .iter()
        .map(|f| absolute(s.cwd, f))
        .chain(
            s.unit
                .externs
                .iter()
                .filter_map(|e| e.path.as_ref())
                .map(|p| absolute(s.cwd, p)),
        )
        .filter(|p| {
            p.extension()
                .is_some_and(|e| matches!(e.to_str(), Some("rlib" | "rmeta")))
                && !p.starts_with(&s.toolchain.sysroot)
        })
        .map(|p| p.with_extension(ext))
        .collect();
    let mut reads = Vec::new();
    for path in libraries {
        let token = s.roots.tokenize_path(&path);
        match s.services.digests.answer(&path) {
            Answer::Have(digest) => reads.push(Read::File {
                path: token,
                digest,
            }),
            Answer::Absent => reads.push(Read::Absent { path: token }),
            Answer::Refused(why) => return Err(Unpublished::FileRefused(path, why).into()),
        }
    }
    Ok(reads)
}

/// An `Absent` read that a rule derived is read again after the run. A file that appeared in
/// the meantime may have been the one that rustc looked for, so nothing is published.
fn recheck_absent(s: &Session<'_>, reads: &[Read]) -> Gate<()> {
    for read in reads {
        let Read::Absent { path } = read else {
            continue;
        };
        let resolved = s
            .roots
            .resolve(path)
            .ok_or_else(|| Unpublished::Raced(PathBuf::from(path.to_string())))?;
        if reread(&resolved) != Answer::Absent {
            return Err(Unpublished::Raced(resolved).into());
        }
    }
    Ok(())
}
