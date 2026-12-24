use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chugun_action::coord::{Coord, trace};
use chugun_action::digest::{Digest, K1};
use chugun_action::error::{Context, Result};
use chugun_action::files::present;
use chugun_action::record::{ActionCache, Record, Scan};
use chugun_action::worktree::{Held, Manifests, older};
use chugun_store::{ContentKey, Store, Verify};

use crate::plan::{self, Cap, Entry, Holder, Inputs, LastUse, Need, Reason};
use crate::report::{CapReport, Kind, Report};
use crate::size::{self, Size};

/// A staging directory or temporary file younger than this can belong to a live process
/// that does not hold the store lock.
const STALE: Duration = Duration::from_secs(3600);

/// A file that is not a record can belong to another version of chugun, so it stays at least this
/// long.
const FOREIGN: Duration = Duration::from_hours(14 * 24);

/// A fact about a file outside the store stays this long after chugun wrote it. A lost fact only
/// costs a new read of the file, or a key that shares less.
const FACT: Duration = Duration::from_hours(30 * 24);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Options {
    pub apply: bool,
    /// How long a record stays that nothing uses.
    pub keep: Duration,
    pub cap: Cap,
}

/// Deletes the unreferenced records and blobs of the store at `root`. Without `apply` it
/// changes nothing and reports what it would delete. With `apply` it holds the exclusive store
/// lock for the whole run, so no publish and no new lease interleaves with the deletes.
///
/// # Errors
/// Returns an error when the store cannot be opened, the lock cannot be taken, or a delete fails.
pub(crate) fn collect(root: &Path, options: Options) -> Result<Report> {
    let store = Store::open(root, Verify::Off)?;
    let coord = Coord::open(root)?;
    let _lock = if options.apply {
        Some(coord.gc_exclusive()?)
    } else {
        None
    };
    let mut run = Run {
        report: Report::new(options.apply),
        store,
        actions: ActionCache::new(root.join("actions")),
        trace: options.apply,
    };
    run.report.store_before = size::tree(root).context(root.display())?;
    run.say(format_args!("lock"));
    run.execute(&coord, options)?;
    run.say(format_args!("unlock"));
    if options.apply {
        run.report.store_after = Some(size::tree(root).context(root.display())?);
    }
    Ok(run.report)
}

struct Run {
    report: Report,
    store: Store,
    actions: ActionCache,
    trace: bool,
}

impl Run {
    fn say(&self, line: std::fmt::Arguments<'_>) {
        if self.trace {
            trace::event(line);
        }
    }

    fn execute(&mut self, coord: &Coord, options: Options) -> Result<()> {
        let scan = self.actions.scan();
        let manifests = Manifests::new(self.store.root()).read_all();
        let now = SystemTime::now();
        let lease_scan = coord.scan_leases()?;
        let leased = leased_keys(&lease_scan.keys);
        let execs = exec_entries(self.store.root());
        for entry in &execs {
            self.say(format_args!("exec {entry}"));
        }
        let exec_leased: BTreeSet<&String> = execs
            .iter()
            .filter(|e| holds_path(&lease_scan.paths, &self.store.root().join("exec").join(e)))
            .collect();
        for (k1, blobs) in blobs_by_key(&scan) {
            let names: Vec<String> = blobs.iter().map(ContentKey::to_hex).collect();
            self.say(format_args!("rec {k1} {}", names.join(" ")));
        }
        let mut roots = Held::default();
        for manifest in &manifests {
            manifest.hold(now, options.keep, &mut roots);
        }
        let held: BTreeSet<K1> = scan
            .records
            .iter()
            .filter(|r| plan::protects(&roots, r))
            .map(|r| r.k1)
            .collect();
        let exec_leased_names: Vec<&str> = exec_leased.iter().map(|e| e.as_str()).collect();
        self.say(format_args!(
            "scan1 {} | {} | {}",
            join(&leased),
            join(&held),
            exec_leased_names.join(" ")
        ));
        self.report.leased = leased.len();
        self.report.rooted = held.len();
        self.report.targets = manifests.iter().filter(|m| !m.present.is_empty()).count();
        self.report.unreadable_records = scan.unreadable;
        self.report.opaque_records = scan.opaque.len();

        let mut doomed: BTreeMap<Entry<'_>, Reason> = plan::plan(&Inputs {
            records: &scan.records,
            stamps: &scan.stamps,
            held: &roots,
            leased: &leased,
            now,
            keep: options.keep,
        })
        .into_iter()
        .map(|(k2, reason)| (Entry::Record(k2), reason))
        .collect();
        doomed.extend(
            scan.opaque
                .iter()
                .filter(|o| {
                    o.k1.is_some_and(|k| !leased.contains(&k))
                        && older(o.modified, now, options.keep.max(FOREIGN))
                })
                .map(|o| (Entry::Opaque(&o.path), Reason::Expired)),
        );
        let sizes = if scan.unreadable == 0 {
            Some(self.blob_sizes()?)
        } else {
            None
        };
        if let Some(sizes) = &sizes {
            let evicted =
                self.plan_eviction(&scan, &doomed, sizes, &leased, &roots, options.cap)?;
            doomed.extend(evicted.into_iter().map(|e| (e, Reason::Evicted)));
        }
        let kept = self.delete_entries(&scan, &doomed)?;
        self.say(format_args!("sweep"));
        if let Some(sizes) = &sizes {
            self.sweep_blobs(&scan, &doomed, &kept, sizes)?;
        }
        let live: BTreeSet<ContentKey> = kept
            .records
            .iter()
            .filter(|r| plan::protects(&roots, r) || leased.contains(&r.k1))
            .flat_map(blobs_of)
            .collect();
        self.sweep_exec(&execs, &exec_leased, &live)?;
        if options.apply {
            clean_stale(self.store.root(), now, &mut self.report)?;
            for manifest in &manifests {
                manifest.compact(now, options.keep)?;
            }
            self.prune_facts(&kept, now)?;
        }
        Ok(())
    }

    fn blob_sizes(&self) -> Result<BTreeMap<ContentKey, u64>> {
        Ok(self
            .store
            .keys()?
            .into_iter()
            .filter_map(|key| {
                let meta = fs::symlink_metadata(self.store.object_path(&key)).ok()?;
                Some((key, Size::of(&meta).physical))
            })
            .collect())
    }

    /// The holders that go so that the store fits under its cap and the disk keeps its floor
    /// of free space, after the deletes of `doomed`.
    fn plan_eviction<'a>(
        &mut self,
        scan: &'a Scan,
        doomed: &BTreeMap<Entry<'_>, Reason>,
        sizes: &BTreeMap<ContentKey, u64>,
        leased: &BTreeSet<K1>,
        roots: &Held,
        cap: Cap,
    ) -> Result<Vec<Entry<'a>>> {
        let holders: Vec<Holder<'_>> = holders(scan, roots)
            .into_iter()
            .filter(|h| !doomed.contains_key(&h.id))
            .collect();
        let named: BTreeSet<&ContentKey> = holders.iter().flat_map(|h| &h.blobs).collect();
        let unnamed: u64 = sizes
            .iter()
            .filter(|(key, _)| !named.contains(key))
            .map(|(_, size)| size)
            .sum();
        let usage = self.report.store_before.physical.saturating_sub(unnamed);
        let free = free_bytes(self.store.root())?.saturating_add(unnamed);
        let need = Need {
            cap: usage.saturating_sub(cap.store),
            floor: cap.floor.saturating_sub(free),
        };
        self.report.cap = Some(CapReport {
            cap,
            usage,
            free,
            need: need.cap.max(need.floor),
        });
        Ok(plan::evict(&holders, sizes, leased, need))
    }

    /// Deletes the doomed records and opaque files, and returns what stays.
    fn delete_entries(
        &mut self,
        scan: &Scan,
        doomed: &BTreeMap<Entry<'_>, Reason>,
    ) -> Result<Kept> {
        let mut kept = Kept::default();
        let mut remaining: BTreeSet<K1> = BTreeSet::new();
        // The keys that lost an entry, with true when an eviction took one.
        let mut lost: BTreeMap<K1, bool> = BTreeMap::new();
        for record in &scan.records {
            let Some(reason) = doomed.get(&Entry::Record(record.k2)) else {
                remaining.insert(record.k1);
                kept.records.push(record.clone());
                continue;
            };
            if self.report.apply {
                self.actions.remove(&record.k1, &record.k2)?;
            }
            self.report.records.entry(*reason).or_default().count += 1;
            *lost.entry(record.k1).or_default() |= *reason == Reason::Evicted;
        }
        for file in &scan.opaque {
            let Some(reason) = doomed.get(&Entry::Opaque(&file.path)) else {
                remaining.extend(file.k1);
                kept.opaque_blobs.extend(&file.blobs);
                continue;
            };
            if self.report.apply {
                self.actions.remove_opaque(file)?;
            }
            self.report.records.entry(*reason).or_default().count += 1;
            if let Some(k1) = file.k1 {
                *lost.entry(k1).or_default() |= *reason == Reason::Evicted;
            }
        }
        for (k1, evicted) in lost.iter().filter(|(k1, _)| !remaining.contains(k1)) {
            if *evicted {
                self.say(format_args!("evict {k1}"));
            } else {
                self.say(format_args!("delrec {k1}"));
            }
        }
        Ok(kept)
    }

    /// An exec clone lives while a session leases its directory or a held record names its blob.
    fn sweep_exec(
        &mut self,
        entries: &[String],
        leased: &BTreeSet<&String>,
        live: &BTreeSet<ContentKey>,
    ) -> Result<()> {
        let live_names: BTreeSet<String> = live.iter().map(ContentKey::to_hex).collect();
        for entry in entries {
            if leased.contains(entry) || live_names.contains(entry) {
                continue;
            }
            let dir = self.store.root().join("exec").join(entry);
            let size = size::tree(&dir).context(dir.display())?;
            if self.report.apply {
                fs::remove_dir_all(&dir).context(dir.display())?;
            }
            self.say(format_args!("delexec {entry}"));
            self.report
                .reclaimed
                .entry(Kind::Exec)
                .or_default()
                .add(size);
        }
        Ok(())
    }

    /// Removes the old stat entries, and the old lineage of libraries that no record delivers.
    fn prune_facts(&mut self, kept: &Kept, now: SystemTime) -> Result<()> {
        let delivered: BTreeSet<String> = kept
            .records
            .iter()
            .flat_map(blobs_of)
            .map(|blob| blob.to_hex())
            .collect();
        for dir in [
            "lineage",
            "statcache",
            "statcache/batch",
            "statcache-archive",
        ] {
            for (path, meta) in aged(&self.store.root().join(dir), now, FACT)? {
                // The name starts with the digest of the library.
                let library = path.file_prefix().unwrap_or_default().to_string_lossy();
                if meta.is_file()
                    && !(dir == "lineage" && delivered.contains(&*library))
                    && fs::remove_file(path).is_ok()
                {
                    self.report.stale.add(Size::of(&meta));
                }
            }
        }
        Ok(())
    }

    fn sweep_blobs(
        &mut self,
        scan: &Scan,
        doomed: &BTreeMap<Entry<'_>, Reason>,
        kept: &Kept,
        sizes: &BTreeMap<ContentKey, u64>,
    ) -> Result<()> {
        let referenced: BTreeSet<ContentKey> = kept
            .records
            .iter()
            .flat_map(blobs_of)
            .chain(kept.opaque_blobs.iter().copied())
            .collect();
        let mut kinds: BTreeMap<ContentKey, Kind> = BTreeMap::new();
        let gone = |r: &&Record| doomed.contains_key(&Entry::Record(r.k2));
        for record in scan.records.iter().filter(gone) {
            for output in &record.outputs {
                kinds.insert(output.blob.0, Kind::Role(output.role.as_str().to_owned()));
            }
            for blob in record.stdout_blob.iter().chain(&record.stderr_blob) {
                kinds.entry(blob.0).or_insert(Kind::Diagnostics);
            }
        }
        for key in sizes.keys() {
            if referenced.contains(key) {
                continue;
            }
            let path = self.store.object_path(key);
            // The blob is already gone.
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if self.report.apply {
                self.store.remove(key)?;
            }
            self.say(format_args!("delblob {}", key.to_hex()));
            let kind = kinds.remove(key).unwrap_or(Kind::Orphan);
            self.report
                .reclaimed
                .entry(kind)
                .or_default()
                .add(Size::of(&meta));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Kept {
    records: Vec<Record>,
    opaque_blobs: BTreeSet<ContentKey>,
}

fn holders<'a>(scan: &'a Scan, roots: &Held) -> Vec<Holder<'a>> {
    let records = scan.records.iter().map(|r| Holder {
        id: Entry::Record(r.k2),
        k1: Some(r.k1),
        blobs: blobs_of(r),
        in_use: roots.current.contains(&r.k2),
        last_use: LastUse::of(r, scan.stamps.get(&r.k2).copied().unwrap_or(UNIX_EPOCH)),
    });
    let opaque = scan.opaque.iter().map(|o| Holder {
        id: Entry::Opaque(&o.path),
        k1: o.k1,
        blobs: o.blobs.iter().copied().collect(),
        in_use: false,
        last_use: LastUse::Created(o.modified),
    });
    records.chain(opaque).collect()
}

fn free_bytes(root: &Path) -> Result<u64> {
    let stat = rustix::fs::statvfs(root)
        .map_err(std::io::Error::from)
        .context(root.display())?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

fn leased_keys(keys: &BTreeSet<String>) -> BTreeSet<K1> {
    keys.iter()
        .filter_map(|hex| Digest::from_hex(hex))
        .map(K1)
        .collect()
}

fn exec_entries(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("exec"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn holds_path(leased: &BTreeSet<PathBuf>, dir: &Path) -> bool {
    leased
        .iter()
        .any(|path| path.starts_with(dir) || dir.starts_with(path))
}

fn blobs_of(record: &Record) -> Vec<ContentKey> {
    record
        .outputs
        .iter()
        .map(|o| o.blob.0)
        .chain(record.stdout_blob.iter().map(|b| b.0))
        .chain(record.stderr_blob.iter().map(|b| b.0))
        .collect()
}

fn blobs_by_key(scan: &Scan) -> BTreeMap<K1, BTreeSet<ContentKey>> {
    let mut map: BTreeMap<K1, BTreeSet<ContentKey>> = BTreeMap::new();
    for record in &scan.records {
        map.entry(record.k1).or_default().extend(blobs_of(record));
    }
    for opaque in &scan.opaque {
        if let Some(k1) = opaque.k1 {
            map.entry(k1)
                .or_default()
                .extend(opaque.blobs.iter().copied());
        }
    }
    map
}

fn join(keys: &BTreeSet<K1>) -> String {
    keys.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The entries of `dir` that are at least `age` old.
fn aged(dir: &Path, now: SystemTime, age: Duration) -> Result<Vec<(PathBuf, fs::Metadata)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        // Another process can remove the entry after the listing.
        let Some(meta) = present(entry.metadata()).context(path.display())? else {
            continue;
        };
        if meta.modified().is_ok_and(|at| older(at, now, age)) {
            found.push((path, meta));
        }
    }
    Ok(found)
}

fn clean_stale(root: &Path, now: SystemTime, report: &mut Report) -> Result<()> {
    for dir in ["staging", "tmp"] {
        for (path, meta) in aged(&root.join(dir), now, STALE)? {
            let (size, gone) = if meta.is_dir() {
                let size = size::tree(&path).context(path.display())?;
                (size, fs::remove_dir_all(&path))
            } else {
                (Size::of(&meta), fs::remove_file(&path))
            };
            if gone.is_ok() {
                report.stale.add(size);
            }
        }
    }
    Ok(())
}
