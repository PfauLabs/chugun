use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{process, thread};

use chugun_action::coord::{Coord, trace};
use chugun_action::digest::{Digest, K1};
use chugun_action::error::{Context, Result};
use chugun_action::files::present;
use chugun_action::record::{ActionCache, Record, Scan};
use chugun_action::worktree::{Held, Manifests, older};
use chugun_store::os::{self, Stat};
use chugun_store::{ContentKey, Store, Verify, volume};

use crate::plan::{self, Cap, Entry, Holder, Inputs, LastUse, Need, Reason};
use crate::report::{CapReport, Kind, Report};
use crate::size::{self, Size};

/// A staging directory or temporary file younger than this can belong to a live process.
const STALE: Duration = Duration::from_secs(3600);

/// The time in which one hold of the store lock starts new work. Each wrapper waits meanwhile.
const HOLD: Duration = Duration::from_millis(10);

/// The time between two looks for a moment without a wrapper in its shared section. The wrappers
/// that waited for the last moment go on in this time.
const PAUSE: Duration = Duration::from_millis(20);

/// Work that found no moment for this long stays for the next collection.
const PATIENCE: Duration = Duration::from_secs(10);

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
/// changes nothing and reports what it would delete. Builds go on meanwhile, see
/// `docs/STORE_GC.md`.
///
/// # Errors
/// Returns an error when the store cannot be opened, the lock cannot be taken, or a delete fails.
pub(crate) fn collect(root: &Path, options: Options) -> Result<Report> {
    let store = Store::open(root, Verify::Off)?;
    let coord = Coord::open(root)?;
    let _only = if options.apply {
        let only = coord.collector_lock()?;
        // A killed run left them.
        for key in store.keys_aside()? {
            store.take_back(&key)?;
        }
        Some(only)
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
        // The order matters. A build that used a record before the scan of the records has its lease
        // until its manifest line is there. A later use changes the stamp of the record.
        let scan = self.actions.scan();
        let lease_scan = coord.scan_leases()?;
        let manifests = Manifests::new(self.store.root()).read_all();
        let now = SystemTime::now();
        let leased = leased_keys(&lease_scan.keys);
        let execs = exec_entries(self.store.root());
        for entry in &execs {
            self.say(format_args!("exec {entry}"));
        }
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
        self.say(format_args!("scan1 {} | {}", join(&leased), join(&held)));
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
        let kept = self.delete_entries(coord, &scan, &doomed)?;
        self.say(format_args!("sweep"));
        if let Some(sizes) = &sizes {
            self.sweep_blobs(coord, &scan, &doomed, &kept, sizes)?;
        }
        let live: BTreeSet<ContentKey> = kept
            .records
            .iter()
            .filter(|r| plan::protects(&roots, r) || leased.contains(&r.k1))
            .flat_map(|record| blobs_of(record))
            .collect();
        self.sweep_exec(coord, execs, &live)?;
        if options.apply {
            clean_stale(self.store.root(), now, &mut self.report)?;
            let shorter = manifests
                .iter()
                .filter_map(|m| m.compacted(now, options.keep));
            self.report.postponed +=
                in_moments(coord, shorter, || Ok(()), |(), manifest| manifest.place())?;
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
                let (path, meta) = self.store.metadata(&key)?;
                Some((key, Size::of(&path, &meta).physical))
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
        let free = volume::free_bytes(self.store.root())
            .context(self.store.root().display())?
            .saturating_add(unnamed);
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

    /// Deletes a doomed file, unless a build has its key now or used the record since the scan.
    /// Returns the reason when the file is gone.
    fn delete_entry(
        &mut self,
        coord: &Coord,
        (k1, file, stamp): (&K1, &Path, SystemTime),
        reason: Option<&Reason>,
    ) -> Result<Option<Reason>> {
        let Some(reason) = reason else {
            return Ok(None);
        };
        if self.report.apply {
            // A build waits for this guard only when it wants the same key.
            let Some(_sole) = coord.sole_interest(k1)? else {
                return Ok(None);
            };
            let now = present(fs::metadata(file).and_then(|meta| meta.modified()));
            if now.context(file.display())?.is_some_and(|now| now != stamp) {
                return Ok(None);
            }
            present(fs::remove_file(file)).context(file.display())?;
        }
        self.report.records.entry(*reason).or_default().count += 1;
        Ok(Some(*reason))
    }

    /// Deletes the doomed records and opaque files, and returns what stays.
    fn delete_entries<'a>(
        &mut self,
        coord: &Coord,
        scan: &'a Scan,
        doomed: &BTreeMap<Entry<'_>, Reason>,
    ) -> Result<Kept<'a>> {
        let mut kept = Kept::default();
        let mut remaining: BTreeSet<K1> = BTreeSet::new();
        // The keys that lost an entry, with true when an eviction took one.
        let mut lost: BTreeMap<K1, bool> = BTreeMap::new();
        for record in &scan.records {
            let file = self.actions.path(&record.k1, &record.k2);
            let stamp = scan.stamps.get(&record.k2).copied().unwrap_or(UNIX_EPOCH);
            let reason = doomed.get(&Entry::Record(record.k2));
            if let Some(reason) = self.delete_entry(coord, (&record.k1, &file, stamp), reason)? {
                *lost.entry(record.k1).or_default() |= reason == Reason::Evicted;
            } else {
                remaining.insert(record.k1);
                kept.records.push(record);
            }
        }
        for file in &scan.opaque {
            let deleted = match &file.k1 {
                Some(k1) => {
                    let reason = doomed.get(&Entry::Opaque(&file.path));
                    self.delete_entry(coord, (k1, &file.path, file.modified), reason)?
                        .map(|reason| (*k1, reason))
                }
                None => None,
            };
            if let Some((k1, reason)) = deleted {
                *lost.entry(k1).or_default() |= reason == Reason::Evicted;
            } else {
                remaining.extend(file.k1);
                kept.opaque_blobs.extend(&file.blobs);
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
        coord: &Coord,
        entries: Vec<String>,
        live: &BTreeSet<ContentKey>,
    ) -> Result<()> {
        let live_names: BTreeSet<String> = live.iter().map(ContentKey::to_hex).collect();
        let exec = self.store.root().join("exec");
        let mut free = Vec::new();
        for entry in entries.into_iter().filter(|e| !live_names.contains(e)) {
            let dir = exec.join(&entry);
            let size = size::tree(&dir).context(dir.display())?;
            free.push((entry, dir, size));
        }
        if !self.report.apply {
            let leased = coord.scan_leases()?.paths;
            free.retain(|(_, dir, _)| !holds_path(&leased, dir));
            for (_, _, size) in free {
                self.reclaim(Kind::Exec, size);
            }
            return Ok(());
        }
        // A session makes or finds its clone and leases it in one hold of the store lock.
        let look = || {
            let leased = coord.scan_leases()?.paths;
            self.say(format_args!(
                "moment {}",
                names_in(&exec, &leased).join(" ")
            ));
            Ok(leased)
        };
        let mut gone = Vec::new();
        let staging = self.store.root().join("staging");
        let postponed = in_moments(coord, free, look, |leased, (entry, dir, size)| {
            if holds_path(leased, &dir) {
                return Ok(());
            }
            let bin = staging.join(format!("exec-{}-{entry}", process::id()));
            if present(os::replace(&dir, &bin))
                .context(dir.display())?
                .is_some()
            {
                self.say(format_args!("delexec {entry}"));
                gone.push((bin, size));
            }
            Ok(())
        })?;
        self.report.postponed += postponed;
        for (bin, size) in gone {
            fs::remove_dir_all(&bin).context(bin.display())?;
            self.reclaim(Kind::Exec, size);
        }
        Ok(())
    }

    fn reclaim(&mut self, kind: Kind, size: Size) {
        self.report.reclaimed.entry(kind).or_default().add(size);
    }

    /// Removes the old stat entries, and the old lineage of libraries that no record delivers.
    fn prune_facts(&mut self, kept: &Kept<'_>, now: SystemTime) -> Result<()> {
        let delivered: BTreeSet<String> = kept
            .records
            .iter()
            .flat_map(|record| blobs_of(record))
            .map(|blob| blob.to_hex())
            .collect();
        for dir in [
            "answers",
            "lineage",
            "statcache",
            "statcache/batch",
            "statcache-archive",
        ] {
            for (path, meta) in aged(&self.store.root().join(dir), now, FACT)? {
                // The name starts with the digest of the library.
                let library = path.file_prefix().unwrap_or_default().to_string_lossy();
                let size = Size::of(&path, &meta);
                if meta.is_file()
                    && !(dir == "lineage" && delivered.contains(&*library))
                    && fs::remove_file(&path).is_ok()
                {
                    self.report.stale.add(size);
                }
            }
        }
        Ok(())
    }

    /// Deletes the blobs that no record names. A publish can find such a blob in the store and write
    /// a record that names it after the scan. So the blobs first go aside, where no later publish
    /// finds them, and each one that a new record names after the end of the earlier publishes comes
    /// back.
    fn sweep_blobs(
        &mut self,
        coord: &Coord,
        scan: &Scan,
        doomed: &BTreeMap<Entry<'_>, Reason>,
        kept: &Kept<'_>,
        sizes: &BTreeMap<ContentKey, u64>,
    ) -> Result<()> {
        let referenced: BTreeSet<ContentKey> = kept
            .records
            .iter()
            .flat_map(|record| blobs_of(record))
            .chain(kept.opaque_blobs.iter().copied())
            .collect();
        let garbage: Vec<&ContentKey> = sizes
            .keys()
            .filter(|key| !referenced.contains(key))
            .collect();
        let named = if self.report.apply && !garbage.is_empty() {
            for key in &garbage {
                self.store.set_aside(key)?;
                self.say(format_args!("aside {}", key.to_hex()));
            }
            await_publishes(coord)?;
            self.say(format_args!("settled"));
            self.named_since(scan)
        } else {
            Named::Only(BTreeSet::new())
        };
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
        for key in garbage {
            if named.holds(key) {
                self.store.take_back(key)?;
                self.say(format_args!("back {}", key.to_hex()));
                continue;
            }
            // The blob is already gone.
            let Some((path, meta)) = self.store.metadata(key) else {
                continue;
            };
            let size = Size::of(&path, &meta);
            if self.report.apply {
                self.store.remove_aside(key)?;
            }
            self.say(format_args!("delblob {}", key.to_hex()));
            self.reclaim(kinds.remove(key).unwrap_or(Kind::Orphan), size);
        }
        Ok(())
    }

    /// The blobs that the files of the record directory name which are new since the scan.
    fn named_since(&self, scan: &Scan) -> Named {
        let added = self.actions.scan_since(scan);
        for (k1, blobs) in blobs_by_key(&added) {
            let names: Vec<String> = blobs.iter().map(ContentKey::to_hex).collect();
            self.say(format_args!("added {k1} {}", names.join(" ")));
        }
        self.say(format_args!("rescan"));
        if added.unreadable > 0 {
            return Named::Unknown;
        }
        let opaque = added.opaque.iter().flat_map(|o| o.blobs.iter().copied());
        Named::Only(
            added
                .records
                .iter()
                .flat_map(blobs_of)
                .chain(opaque)
                .collect(),
        )
    }
}

/// What the new records name.
enum Named {
    Only(BTreeSet<ContentKey>),
    /// A record cannot be read, so it can name each blob.
    Unknown,
}

impl Named {
    fn holds(&self, key: &ContentKey) -> bool {
        match self {
            Self::Only(keys) => keys.contains(key),
            Self::Unknown => true,
        }
    }
}

/// Waits for the end of each publish that runs now. In a moment in which nobody holds the store lock,
/// no publish runs. With many builds, such a moment can stay away, so the end of each build that lives
/// now is enough too. The builds do not wait.
fn await_publishes(coord: &Coord) -> Result<()> {
    let before = coord.scan_leases()?.builds;
    while coord.quiet_moment()?.is_none() && !coord.scan_leases()?.builds.is_disjoint(&before) {
        thread::sleep(PAUSE);
    }
    Ok(())
}

/// Does the work while no wrapper is in its shared section. One hold of the store lock takes `look`,
/// `HOLD` and one step. Returns how much is left when no moment came for `PATIENCE`.
fn in_moments<T, S>(
    coord: &Coord,
    work: impl IntoIterator<Item = T>,
    look: impl Fn() -> Result<S>,
    mut step: impl FnMut(&S, T) -> Result<()>,
) -> Result<usize> {
    let mut work = work.into_iter().peekable();
    let mut idle = Instant::now();
    while work.peek().is_some() {
        if let Some(_moment) = coord.quiet_moment()? {
            let start = Instant::now();
            let seen = look()?;
            for item in work.by_ref() {
                step(&seen, item)?;
                if start.elapsed() >= HOLD {
                    break;
                }
            }
            idle = Instant::now();
        } else if idle.elapsed() >= PATIENCE {
            return Ok(work.count());
        }
        thread::sleep(PAUSE);
    }
    Ok(0)
}

#[derive(Default)]
struct Kept<'a> {
    records: Vec<&'a Record>,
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

/// The entries of `exec` that a leased path is in.
fn names_in(exec: &Path, leased: &BTreeSet<PathBuf>) -> Vec<String> {
    let below = leased
        .iter()
        .filter_map(|path| path.strip_prefix(exec).ok());
    below
        .filter_map(|path| Some(path.iter().next()?.to_string_lossy().into_owned()))
        .collect()
}

fn holds_path(leased: &BTreeSet<PathBuf>, dir: &Path) -> bool {
    leased
        .iter()
        .any(|path| path.starts_with(dir) || dir.starts_with(path))
}

fn blobs_of(record: &Record) -> Vec<ContentKey> {
    record.blobs().map(|blob| blob.0).collect()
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
            // A clone has the time of its source, so a file of now can look old.
            let since = Stat::with(&path, &meta).map(|stat| stat.changed_ns);
            let changed = since.ok().and_then(|ns| u64::try_from(ns).ok());
            let changed = changed.map(|ns| UNIX_EPOCH + Duration::from_nanos(ns));
            if !changed.is_some_and(|at| older(at, now, STALE)) {
                continue;
            }
            let (size, gone) = if meta.is_dir() {
                let size = size::tree(&path).context(path.display())?;
                (size, fs::remove_dir_all(&path))
            } else {
                (Size::of(&path, &meta), fs::remove_file(&path))
            };
            if gone.is_ok() {
                report.stale.add(size);
            }
        }
    }
    Ok(())
}
