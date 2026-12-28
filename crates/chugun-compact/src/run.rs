use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use chugun_action::coord::{Coord, GcGuard};
use chugun_action::digest::K2;
use chugun_action::error::{Context, Result};
use chugun_action::files::present;
use chugun_action::record::{ActionCache, Record};
use chugun_action::services::store_root;
use chugun_action::snapshot::Fingerprint;
use chugun_action::worktree::{Manifest, Manifests};
use chugun_store::os::Stat;
use chugun_store::{ContentKey, Footprint, Packed, Store, Verify, has_clones, share_file};
use chugun_sweep::{ProfileLock, lock_profile};

use crate::disk;
use crate::parts;
use crate::place::{Loose, Ready, settle};
use crate::press::Stage;
use crate::target::{self, Contents};

/// One batch needs the space of its files a second time. A build that starts before the batch is
/// ready makes its work useless, so a batch is small.
const BATCH_BYTES: u64 = 32 << 20;
const BATCH_FILES: usize = 512;

/// The number of problems that the text of a report names.
const NAMED: usize = 10;

const HELP: &str = "\
Usage: chugun compact

Compresses the store and the target directories that chugun knows, on APFS and on btrfs. Each
program still reads the plain bytes, and Cargo builds nothing again. On a file system without
clones, such as ext4, it compresses only the store. chugun does this by itself after builds, unless
~/.config/chugun/config.toml has `compress = false`.
";

/// Files that got a compressed copy, with the space that each one took and takes alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub files: u64,
    pub before: u64,
    pub after: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub store: Saved,
    pub targets: Saved,
    /// The plain length of the parts of files that share the space of equal parts since this run.
    pub shared: u64,
    /// Profile directories that a build used.
    pub busy: BTreeSet<PathBuf>,
    /// What stayed as it was because of an error.
    pub problems: Vec<String>,
}

impl Report {
    /// The value, or `None` after an error. A file that is gone is no problem: a build or the
    /// user can delete it at any time.
    fn keep<T>(&mut self, path: &Path, result: io::Result<T>) -> Option<T> {
        match present(result) {
            Ok(value) => value,
            Err(e) => {
                let problem = format!("{}: {e}", path.display());
                // The compression and the search for equal parts can fail at the same file.
                if !self.problems.contains(&problem) {
                    self.problems.push(problem);
                }
                None
            }
        }
    }
}

impl Saved {
    fn add(&mut self, before: u64, after: u64) {
        self.files += 1;
        self.before += before;
        self.after += after;
    }

    pub fn join(&mut self, other: Self) {
        self.files += other.files;
        self.before += other.before;
        self.after += other.after;
    }
}

pub fn main(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprint!("{HELP}");
        return ExitCode::from(2);
    }
    match store_root().and_then(|root| run(&root)) {
        Ok(report) => {
            print!("{}", text(&report));
            for problem in report.problems.iter().take(NAMED) {
                eprintln!("chugun compact: {problem}");
            }
            if let Some(more @ 1..) = report.problems.len().checked_sub(NAMED) {
                eprintln!("chugun compact: {more} more files or directories stay as they are");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun compact: {e}");
            ExitCode::FAILURE
        }
    }
}

fn text(report: &Report) -> String {
    let mut out = String::new();
    for (name, saved) in [
        ("store", report.store),
        ("target directories", report.targets),
    ] {
        let _ = writeln!(
            out,
            "{name}: {} files, {} MB now {} MB",
            saved.files,
            saved.before >> 20,
            saved.after >> 20
        );
    }
    if report.shared > 0 {
        let _ = writeln!(
            out,
            "equal parts: {} MB share their space",
            report.shared >> 20
        );
    }
    if !report.busy.is_empty() {
        let _ = writeln!(out, "{} profiles are in use and wait", report.busy.len());
    }
    out
}

/// Compresses each file of the store and of the known target directories. Only one run works on a store at a time, and another one returns at once.
///
/// # Errors
/// Returns an error when the store cannot be read. What goes wrong in one file or one directory
/// is in the report, and the others go on.
pub fn run(root: &Path) -> Result<Report> {
    work(root, None)
}

/// Compresses the store and only `profiles`, which a build used during the run before.
///
/// # Errors
/// See [`run`].
pub fn run_again(root: &Path, profiles: &BTreeSet<PathBuf>) -> Result<Report> {
    work(root, Some(profiles))
}

/// True when the file system of `dir` can compress a file that each program still reads as before.
///
/// # Errors
/// Returns an error when a file cannot be written to `dir`.
pub fn can_compress(dir: &Path) -> io::Result<bool> {
    let stage = Stage::new(dir)?;
    let sample = stage.free();
    fs::write(&sample, vec![0u8; 1 << 20])?;
    // The mount options and the attributes of the directory also decide.
    let copies = stage.press(&[&sample])?;
    Ok(matches!(&copies[..], [Ok(Some(_))]))
}

fn work(root: &Path, only: Option<&BTreeSet<PathBuf>>) -> Result<Report> {
    let mut report = Report::default();
    let coord = Coord::open(root)?;
    let Some(_only) = coord.compact_lock()? else {
        return Ok(report);
    };
    let store = Store::open(root, Verify::Off)?;
    let staging = staging(&store);
    if !can_compress(&staging).context(staging.display())? {
        pack_store(&store, &coord, &mut report)?;
        return Ok(report);
    }
    press_store(&store, &coord, &mut report)?;
    let actions = ActionCache::new(root.join("actions"));
    let records: BTreeMap<K2, Record> = actions
        .scan()
        .records
        .into_iter()
        .map(|record| (record.k2, record))
        .collect();
    let manifests = Manifests::new(root).read_all();
    for manifest in &manifests {
        let blobs = blobs(manifest, &records);
        for profile in target::profiles(manifest) {
            if only.is_some_and(|only| !only.contains(&profile)) {
                continue;
            }
            let job = Profile {
                dir: &profile,
                store: &store,
                blobs: &blobs,
                coord: &coord,
            };
            let done = job.press(&mut report);
            report.keep(&profile, done);
        }
    }
    let new = report.store.files + report.targets.files > 0;
    if cfg!(target_os = "linux") && (only.is_none() || new) {
        share_parts(&store, &manifests, &mut report)?;
    }
    Ok(report)
}

/// Needs no lock, also not the one of Cargo: the kernel compares the bytes and shares them in one
/// step, and no file gets another inode or another time.
fn share_parts(store: &Store, manifests: &[Manifest], report: &mut Report) -> Result<()> {
    let volume = Stat::of(store.root()).context(store.root().display())?.dev;
    let mut paths = Vec::new();
    for key in store.keys()? {
        let path = store.object_path(&key);
        let meta = report.keep(&path, fs::symlink_metadata(&path));
        paths.extend(
            meta.is_some_and(|meta| disk::is_worth(&meta))
                .then_some(path),
        );
    }
    for profile in manifests.iter().flat_map(target::profiles) {
        let stat = report.keep(&profile, Stat::of(&profile));
        if stat.is_some_and(|stat| stat.dev == volume) {
            let contents = report.keep(&profile, Contents::of(&profile));
            paths.extend(contents.into_iter().flat_map(Contents::worth));
        }
    }
    let failed = |path: &Path, e| {
        report.keep::<()>(path, Err(e));
    };
    let shared = parts::share_equal(store.root(), &paths, failed);
    report.shared = report.keep(store.root(), shared).unwrap_or(0);
    Ok(())
}

fn press_store(store: &Store, coord: &Coord, report: &mut Report) -> Result<()> {
    let mut loose = Vec::new();
    for key in store.keys()? {
        let path = store.object_path(&key);
        let meta = report.keep(&path, fs::symlink_metadata(&path));
        if meta.is_some_and(|meta| disk::is_loose(&path, &meta)) {
            loose.push(Loose {
                path,
                other_names: Vec::new(),
            });
        }
    }
    let staging = staging(store);
    for batch in batches(loose) {
        let stage = Stage::new(&staging).context(staging.display())?;
        let ready = pressed(&stage, &batch, report).context("compress the store")?;
        settle(&ready).context("write the store")?;
        let _objects = keep_objects(coord)?;
        let saved = place(ready, report);
        report.store.join(saved);
    }
    Ok(())
}

/// For a file system without compression, such as ext4. Without clones, an object shares its space
/// with no file, so the store keeps it packed. With clones, a packed object would take space that a
/// plain one does not.
fn pack_store(store: &Store, coord: &Coord, report: &mut Report) -> Result<()> {
    let staging = staging(store);
    if has_clones(&staging).context(staging.display())? {
        return Ok(());
    }
    for key in store.keys()? {
        let path = store.object_path(&key);
        let meta = report.keep(&path, fs::symlink_metadata(&path));
        if !meta.is_some_and(|meta| disk::is_loose(&path, &meta)) {
            continue;
        }
        let _objects = keep_objects(coord)?;
        let packed = store.pack(&key).map_err(io::Error::other);
        if let Some(Packed { before, after }) = report.keep(&path, packed).flatten() {
            report.store.add(before, after);
        }
    }
    Ok(())
}

/// No collector removes or moves an object until the drop. One of chugun 0.4.5 or older knows only the
/// store lock.
fn keep_objects(coord: &Coord) -> Result<(File, GcGuard)> {
    Ok((coord.collector_lock()?, coord.gc_shared()?))
}

fn staging(store: &Store) -> PathBuf {
    store.root().join("staging")
}

/// The object that each output of a present unit came from.
fn blobs(manifest: &Manifest, records: &BTreeMap<K2, Record>) -> BTreeMap<PathBuf, ContentKey> {
    let mut found = BTreeMap::new();
    for used in &manifest.uses {
        let dep_info = manifest.target.join(&used.unit);
        let record = used.record.and_then(|k2| records.get(&k2));
        if let (Some(dir), Some(record)) = (dep_info.parent(), record) {
            for output in &record.outputs {
                found.insert(dir.join(&output.name), output.blob.0);
            }
        }
    }
    found
}

struct Profile<'a> {
    dir: &'a Path,
    store: &'a Store,
    blobs: &'a BTreeMap<PathBuf, ContentKey>,
    coord: &'a Coord,
}

impl Profile<'_> {
    fn press(&self, report: &mut Report) -> io::Result<()> {
        let contents = {
            // No build script runs, so each `OUT_DIR` looks like one.
            let Some(_build_lock) = self.lock(report)? else {
                return Ok(());
            };
            Contents::of(self.dir)?
        };
        let staging = staging(self.store);
        if Stat::of(self.dir)?.dev != Stat::of(&staging)?.dev {
            return Err(io::Error::other("not on the volume of the store"));
        }
        for batch in batches(contents.loose()) {
            let stage = Stage::new(&staging)?;
            let (mut ready, mut rest) = (Vec::new(), Vec::new());
            for file in &batch {
                let object = file.names().find_map(|name| self.blobs.get(name));
                let object = object.map(|key| self.store.object_path(key));
                // The file shares the space of the object. The next run compresses both.
                if object.as_deref().is_some_and(is_loose) {
                    continue;
                }
                let clone = clone_of(&stage, file, object.as_deref());
                match report.keep(&file.path, clone).flatten() {
                    Some(copy) => ready.push(copy),
                    None => rest.push(file),
                }
            }
            ready.extend(pressed(&stage, rest, report)?);
            if !self.place(ready, report)? {
                return Ok(());
            }
        }
        let copies = contents.copies();
        let stage = Stage::new(&staging)?;
        let mut ready = Vec::new();
        for (file, sources) in &copies {
            let clone = clone_of(&stage, file, sources.iter().copied());
            ready.extend(report.keep(&file.path, clone).flatten());
        }
        self.place(ready, report)?;
        Ok(())
    }

    /// The lock of Cargo. `None` when a build has it, or when the directory is gone.
    fn lock(&self, report: &mut Report) -> io::Result<Option<ProfileLock>> {
        let lock = lock_profile(self.dir)?;
        if matches!(lock, ProfileLock::Held) {
            report.busy.insert(self.dir.to_owned());
        }
        Ok(matches!(lock, ProfileLock::Acquired(_)).then_some(lock))
    }

    /// Only this part and the listing need the lock of Cargo, and both are short, so a build does
    /// not wait for the compression. False when a build runs.
    fn place(&self, mut ready: Vec<Ready<'_>>, report: &mut Report) -> io::Result<bool> {
        settle(&ready)?;
        let Some(_build_lock) = self.lock(report)? else {
            return Ok(false);
        };
        let sessions = self.coord.scan_leases();
        let held = sessions.map_err(io::Error::other)?.paths;
        ready.retain(|copy| !held.iter().any(|dir| copy.path().starts_with(dir)));
        let saved = place(ready, report);
        report.targets.join(saved);
        Ok(true)
    }
}

fn is_loose(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| disk::is_loose(path, &meta))
}

/// A clone of the first compressed file among `sources` that has the bytes of `file`. It takes
/// no space of its own.
fn clone_of<'f, 's>(
    stage: &Stage,
    file: &'f Loose,
    sources: impl IntoIterator<Item = &'s Path>,
) -> io::Result<Option<Ready<'f>>> {
    let before = Fingerprint::of(&file.path)?;
    let length = fs::metadata(&file.path)?.len();
    for source in sources {
        let Some(from) = present(fs::metadata(source))? else {
            continue;
        };
        let clone = stage.free();
        // The collector can delete the source after this look at it.
        if Footprint::of(source, &from).compressed
            && from.len() == length
            && present(share_file(source, &clone))? == Some(true)
            && let Some(copy) = Ready::check(file, clone, before)?
        {
            return Ok(Some(copy));
        }
    }
    Ok(None)
}

fn pressed<'f>(
    stage: &Stage,
    files: impl IntoIterator<Item = &'f Loose>,
    report: &mut Report,
) -> io::Result<Vec<Ready<'f>>> {
    let mut before = Vec::new();
    for file in files {
        let fingerprint = Fingerprint::of(&file.path);
        before.extend(report.keep(&file.path, fingerprint).map(|now| (file, now)));
    }
    let paths: Vec<&Path> = before.iter().map(|(file, _)| file.path.as_path()).collect();
    let copies = stage.press(&paths)?;
    let mut ready = Vec::new();
    for ((file, before), copy) in before.into_iter().zip(copies) {
        if let Some(copy) = report.keep(&file.path, copy).flatten() {
            let checked = Ready::check(file, copy, before);
            ready.extend(report.keep(&file.path, checked).flatten());
        }
    }
    Ok(ready)
}

fn place(ready: Vec<Ready<'_>>, report: &mut Report) -> Saved {
    let mut saved = Saved::default();
    for copy in ready {
        let path = copy.path().to_owned();
        let done = copy.space().and_then(|space| Ok((space, copy.place()?)));
        if let Some(((before, after), true)) = report.keep(&path, done) {
            saved.add(before, after);
        }
    }
    saved
}

fn batches(files: Vec<Loose>) -> Vec<Vec<Loose>> {
    let mut out = Vec::new();
    let (mut batch, mut bytes) = (Vec::new(), 0u64);
    for file in files {
        // A file that is gone since the listing adds nothing.
        bytes += fs::metadata(&file.path).map_or(0, |meta| meta.len());
        batch.push(file);
        if bytes >= BATCH_BYTES || batch.len() >= BATCH_FILES {
            out.push(std::mem::take(&mut batch));
            bytes = 0;
        }
    }
    if !batch.is_empty() {
        out.push(batch);
    }
    out
}
