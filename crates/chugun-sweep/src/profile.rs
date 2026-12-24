use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::delete::{purge_trash, remove_empty_trash, remove_version};
use crate::leases::holds;
use crate::lock::{ProfileLock, UnitLock, lock_profile, lock_unit};
use crate::measure::{Category, Size, measure};
use crate::plan::{Verdict, plan};
use crate::report::{Bucket, LockState, ProfileReport, TargetReport};
use crate::scan::{Version, abandoned, scan};

const MAX_DEPTH: usize = 3;
const NON_PROFILE_DIRS: [&str; 8] = [
    "build",
    "incremental",
    "deps",
    ".fingerprint",
    "examples",
    "doc",
    "package",
    ".chugun-trash",
];

#[derive(Clone, Copy)]
pub(crate) struct Options<'a> {
    pub(crate) delete: bool,
    pub(crate) min_age: Duration,
    pub(crate) leased: &'a [PathBuf],
}

pub(crate) fn sweep_target(target: &Path, options: Options<'_>) -> TargetReport {
    let mut report = TargetReport {
        path: target.to_path_buf(),
        profiles: Vec::new(),
        skipped_locked: false,
        error: None,
    };
    let mut found = Vec::new();
    if let Err(e) = discover(target, 0, &mut found) {
        report.error = Some(e.to_string());
        return report;
    }
    found.sort();
    let probed: Vec<Probed> = found.into_iter().map(Probed::new).collect();
    let mut options = options;
    if options.delete && probed.iter().any(|p| p.lock == LockState::Held) {
        report.skipped_locked = true;
        options.delete = false;
    }
    let now = SystemTime::now();
    for probe in probed {
        report.profiles.push(sweep_profile(probe, options, now));
    }
    report
}

/// Report mode drops the locks at once so a running Cargo never waits for chugun.
struct Probed {
    path: PathBuf,
    lock: LockState,
    guard: Vec<File>,
    error: Option<String>,
}

impl Probed {
    fn new(path: PathBuf) -> Self {
        let (lock, guard, error) = match lock_profile(&path) {
            Ok(ProfileLock::Acquired(files)) => (LockState::Free, files, None),
            Ok(ProfileLock::Held) => (LockState::Held, Vec::new(), None),
            Ok(ProfileLock::NoLockFile) => (LockState::NoLockFile, Vec::new(), None),
            Err(e) => (LockState::NoLockFile, Vec::new(), Some(e.to_string())),
        };
        Probed {
            path,
            lock,
            guard,
            error,
        }
    }
}

fn discover(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) -> io::Result<()> {
    if dir.join("build").is_dir() {
        found.push(dir.to_path_buf());
        return Ok(());
    }
    if depth >= MAX_DEPTH {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let skip = NON_PROFILE_DIRS.iter().any(|n| name == *n);
        if entry.file_type()?.is_dir() && !skip {
            discover(&entry.path(), depth + 1, found).or_else(ignore_unreadable)?;
        }
    }
    Ok(())
}

fn ignore_unreadable(e: io::Error) -> io::Result<()> {
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => Ok(()),
        _ => Err(e),
    }
}

fn sweep_profile(probe: Probed, options: Options<'_>, now: SystemTime) -> ProfileReport {
    let mut report = ProfileReport::new(probe.path.clone());
    report.lock = probe.lock;
    report.error = probe.error;
    let guard = if options.delete && probe.lock == LockState::Free {
        Some(probe.guard)
    } else {
        None
    };
    if let Err(e) = fill(&mut report, &probe.path, options, now, guard) {
        report.error = Some(e.to_string());
    }
    report
}

fn fill(
    report: &mut ProfileReport,
    path: &Path,
    options: Options<'_>,
    now: SystemTime,
    guard: Option<Vec<File>>,
) -> io::Result<()> {
    let versions = scan(path)?;
    let plan = plan(&versions, options.min_age, now);
    report.units = plan.units;
    report.multi_version_units = plan.multi_version_units;
    let mut seen = HashSet::new();
    let mut reclaim_sizes = Vec::new();
    for (version, verdict) in plan.judged {
        let bucket = match verdict {
            Verdict::Newest => continue,
            Verdict::Reclaim => &mut report.reclaim,
            Verdict::Pinned => &mut report.pinned,
            Verdict::TooYoung => &mut report.too_young,
            Verdict::Unclassified => &mut report.unclassified,
        };
        let breakdown = measure(
            &version.base,
            version.paths().cloned(),
            version.executable(),
            &mut seen,
        )?;
        let mut size = Size::default();
        for (category, part) in breakdown {
            size.add(part);
            if verdict == Verdict::Reclaim {
                report.categories.entry(category).or_default().add(part);
            }
        }
        bucket.add(size);
        if verdict == Verdict::Reclaim {
            reclaim_sizes.push((version, size));
        }
    }
    let mut states = Vec::new();
    for (state, changed) in abandoned(path, &versions)? {
        if now.duration_since(changed).unwrap_or_default() < options.min_age {
            continue;
        }
        let mut size = Size::default();
        for (category, part) in measure(path, [state.clone()], Category::Other, &mut seen)? {
            size.add(part);
            report.categories.entry(category).or_default().add(part);
        }
        report.abandoned.add(size);
        states.push(state);
    }
    if let (true, Some(_files)) = (options.delete, guard) {
        delete_all(report, path, &reclaim_sizes, options.leased)?;
        for state in states {
            fs::remove_dir_all(state)?;
        }
    }
    Ok(())
}

fn delete_all(
    report: &mut ProfileReport,
    profile: &Path,
    reclaim: &[(&Version, Size)],
    leased: &[PathBuf],
) -> io::Result<()> {
    purge_trash(profile)?;
    for &(unit, size) in reclaim {
        if unit.paths().any(|path| holds(leased, path)) {
            report.unit_locked.add(size);
            continue;
        }
        let _unit_guard = match lock_unit(&unit.main)? {
            UnitLock::Acquired(file) => file,
            UnitLock::Busy => {
                report.unit_locked.add(size);
                continue;
            }
        };
        remove_version(profile, unit)?;
        report.deleted.add(size);
    }
    remove_empty_trash(profile)
}

pub(crate) fn total_reclaim(reports: &[TargetReport]) -> Bucket {
    let mut total = Bucket::default();
    for r in reports {
        let b = r.reclaim();
        total.versions += b.versions;
        total.size.add(b.size);
    }
    total
}
