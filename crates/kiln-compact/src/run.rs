use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use kiln_action::coord::Coord;
use kiln_action::digest::K2;
use kiln_action::error::{Context, Result};
use kiln_action::files::present;
use kiln_action::record::{ActionCache, Record};
use kiln_action::services::store_root;
use kiln_action::snapshot::Fingerprint;
use kiln_action::worktree::{Manifest, Manifests};
use kiln_store::{ContentKey, Store, Verify, clone_file};
use kiln_sweep::{ProfileLock, lock_profile};
use rustix::process::{Pid, test_kill_process};

use crate::disk;
use crate::place::{Loose, Ready, settle};
use crate::press::{STAGE_NAME, Stage};
use crate::target::{self, Contents};

/// One batch needs the space of its files a second time.
const BATCH_BYTES: u64 = 256 << 20;
const BATCH_FILES: usize = 512;

const HELP: &str = "\
Usage: kiln compact

Compresses the store and the target directories that kiln knows, with the compression of
the file system. Each program still reads the plain bytes, and Cargo sees no change. kiln does
this by itself after builds, unless ~/.config/kiln/config.toml has `compress = false`.
";

/// Files that got a compressed copy, with the space that each one took and takes alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub files: u64,
    pub before: u64,
    pub after: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub store: Saved,
    pub targets: Saved,
    /// Profile directories that a build used.
    pub busy: u64,
}

impl Saved {
    fn add(&mut self, before: u64, after: u64) {
        self.files += 1;
        self.before += before;
        self.after += after;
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
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("kiln compact: {e}");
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
    if report.busy > 0 {
        let _ = writeln!(out, "{} profiles are in use and wait", report.busy);
    }
    out
}

/// Compresses each file of the store and of the known target directories. Only one run works on a store at a time, and another one returns at once.
///
/// # Errors
/// Returns an error when the store cannot be read, or when a file cannot be copied. Each file
/// that was replaced until then is complete.
pub fn run(root: &Path) -> Result<Report> {
    let mut report = Report::default();
    if !cfg!(target_os = "macos") {
        return Ok(report);
    }
    let coord = Coord::open(root)?;
    let Some(_only) = coord.compact_lock()? else {
        return Ok(report);
    };
    let store = Store::open(root, Verify::Off)?;
    press_store(&store, &coord, &mut report)?;
    let actions = ActionCache::new(root.join("actions"));
    let records: BTreeMap<K2, Record> = actions
        .scan()
        .records
        .into_iter()
        .map(|record| (record.k2, record))
        .collect();
    for manifest in Manifests::new(root).read_all() {
        let blobs = blobs(&manifest, &records);
        for profile in target::profiles(&manifest) {
            let job = Profile {
                dir: &profile,
                store: &store,
                blobs: &blobs,
                coord: &coord,
            };
            job.press(&mut report).context(profile.display())?;
        }
    }
    Ok(report)
}

fn press_store(store: &Store, coord: &Coord, report: &mut Report) -> Result<()> {
    let mut loose = Vec::new();
    for key in store.keys()? {
        let path = store.object_path(&key);
        let meta = present(fs::symlink_metadata(&path)).context(path.display())?;
        if meta.is_some_and(|meta| disk::is_loose(&meta)) {
            loose.push(Loose {
                path,
                other_names: Vec::new(),
            });
        }
    }
    let staging = store.root().join("staging");
    for batch in batches(loose) {
        let stage = Stage::new(&staging).context(staging.display())?;
        let ready = pressed(&stage, &batch).context("compress the store")?;
        settle(&ready).context("write the store")?;
        // The collector deletes no object while the lock is held.
        let _shared = coord.gc_shared()?;
        place(ready, &mut report.store).context("replace an object")?;
    }
    Ok(())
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
        match lock_profile(self.dir)? {
            ProfileLock::Acquired(_) => {}
            ProfileLock::Held => {
                report.busy += 1;
                return Ok(());
            }
            ProfileLock::NoLockFile => return Ok(()),
        }
        remove_dead_stages(self.dir)?;
        for batch in batches(Contents::of(self.dir)?.loose()) {
            let stage = Stage::new(self.dir)?;
            let (mut ready, mut rest) = (Vec::new(), Vec::new());
            for file in &batch {
                let object = file.names().find_map(|name| self.blobs.get(name));
                let object = object.map(|key| self.store.object_path(key));
                match clone_of(&stage, file, object.as_deref())? {
                    Some(copy) => ready.push(copy),
                    None => rest.push(file),
                }
            }
            ready.extend(pressed(&stage, rest)?);
            if !self.place(ready, report)? {
                return Ok(());
            }
        }
        let contents = Contents::of(self.dir)?;
        let copies = contents.copies();
        let stage = Stage::new(self.dir)?;
        let mut ready = Vec::new();
        for (file, sources) in &copies {
            ready.extend(clone_of(&stage, file, sources.iter().copied())?);
        }
        self.place(ready, report)?;
        Ok(())
    }

    /// Only this part needs the lock of Cargo, and it is short, so a build does not wait for the
    /// compression. False when a build runs.
    fn place(&self, mut ready: Vec<Ready<'_>>, report: &mut Report) -> io::Result<bool> {
        settle(&ready)?;
        let sessions = self.coord.scan_leases();
        let held = sessions.map_err(io::Error::other)?.paths;
        ready.retain(|copy| !held.iter().any(|dir| copy.path().starts_with(dir)));
        let ProfileLock::Acquired(_build_lock) = lock_profile(self.dir)? else {
            report.busy += 1;
            return Ok(false);
        };
        place(ready, &mut report.targets)?;
        Ok(true)
    }
}

/// A clone of the first compressed file among `sources` that has the bytes of `file`. It takes
/// no space of its own.
fn clone_of<'f, 's>(
    stage: &Stage,
    file: &'f Loose,
    sources: impl IntoIterator<Item = &'s Path>,
) -> io::Result<Option<Ready<'f>>> {
    let Some(meta) = present(fs::metadata(&file.path))? else {
        return Ok(None);
    };
    for source in sources {
        let Some(from) = present(fs::metadata(source))? else {
            continue;
        };
        let clone = stage.free();
        // A store on another volume cannot share its space.
        if !disk::is_loose(&from) && from.len() == meta.len() && clone_file(source, &clone).is_ok()
        {
            let Some(before) = present(Fingerprint::of(&file.path))? else {
                return Ok(None);
            };
            if let Some(copy) = Ready::check(file, clone, before)? {
                return Ok(Some(copy));
            }
        }
    }
    Ok(None)
}

fn pressed<'f>(
    stage: &Stage,
    files: impl IntoIterator<Item = &'f Loose>,
) -> io::Result<Vec<Ready<'f>>> {
    let mut before = Vec::new();
    for file in files {
        // A file that is gone has nothing to compress.
        if let Some(fingerprint) = present(Fingerprint::of(&file.path))? {
            before.push((file, fingerprint));
        }
    }
    let paths: Vec<&Path> = before.iter().map(|(file, _)| file.path.as_path()).collect();
    let copies = stage.press(&paths)?;
    let mut ready = Vec::new();
    for ((file, before), copy) in before.into_iter().zip(copies) {
        if let Some(copy) = copy {
            ready.extend(Ready::check(file, copy, before)?);
        }
    }
    Ok(ready)
}

fn place(ready: Vec<Ready<'_>>, saved: &mut Saved) -> io::Result<()> {
    for copy in ready {
        // A build that ended before this lock can have removed the file.
        let Some((before, after)) = present(copy.space())? else {
            continue;
        };
        if copy.place()? {
            saved.add(before, after);
        }
    }
    Ok(())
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

/// A run that was killed leaves its stage in the profile. The name holds the process.
fn remove_dead_stages(profile: &Path) -> io::Result<()> {
    let mut dead = BTreeSet::new();
    for entry in fs::read_dir(profile)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        let Some((pid, _)) = name
            .and_then(|name| name.strip_prefix(STAGE_NAME))
            .and_then(|rest| rest.split_once('-'))
        else {
            continue;
        };
        let pid = pid.parse().ok().and_then(Pid::from_raw);
        if pid.is_some_and(|pid| test_kill_process(pid).is_err()) {
            dead.insert(path);
        }
    }
    dead.iter().try_for_each(fs::remove_dir_all)
}
