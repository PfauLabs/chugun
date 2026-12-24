use std::fmt::Write;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::measure::{Breakdown, Size};

const GIB: u64 = 1 << 30;

#[derive(Clone, Copy, Default)]
pub(crate) struct Bucket {
    pub(crate) versions: usize,
    pub(crate) size: Size,
}

impl Bucket {
    pub(crate) fn add(&mut self, size: Size) {
        self.versions += 1;
        self.size.add(size);
    }

    fn merge(&mut self, other: Bucket) {
        self.versions += other.versions;
        self.size.add(other.size);
    }

    fn to_json(self) -> Value {
        json!({
            "versions": self.versions,
            "apparent_bytes": self.size.apparent,
            "physical_bytes": self.size.physical,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockState {
    Free,
    Held,
    NoLockFile,
}

impl LockState {
    fn name(self) -> &'static str {
        match self {
            LockState::Free => "free",
            LockState::Held => "held",
            LockState::NoLockFile => "no-lock-file",
        }
    }
}

pub(crate) struct ProfileReport {
    pub(crate) path: PathBuf,
    pub(crate) lock: LockState,
    pub(crate) units: usize,
    pub(crate) multi_version_units: usize,
    pub(crate) reclaim: Bucket,
    pub(crate) pinned: Bucket,
    pub(crate) too_young: Bucket,
    pub(crate) unclassified: Bucket,
    /// Incremental states whose unit is gone.
    pub(crate) abandoned: Bucket,
    pub(crate) unit_locked: Bucket,
    pub(crate) deleted: Bucket,
    pub(crate) categories: Breakdown,
    pub(crate) error: Option<String>,
}

impl ProfileReport {
    pub(crate) fn new(path: PathBuf) -> Self {
        ProfileReport {
            path,
            lock: LockState::Free,
            units: 0,
            multi_version_units: 0,
            reclaim: Bucket::default(),
            pinned: Bucket::default(),
            too_young: Bucket::default(),
            unclassified: Bucket::default(),
            abandoned: Bucket::default(),
            unit_locked: Bucket::default(),
            deleted: Bucket::default(),
            categories: Breakdown::new(),
            error: None,
        }
    }

    fn to_json(&self) -> Value {
        let categories: serde_json::Map<String, Value> = self
            .categories
            .iter()
            .map(|(c, s)| {
                (
                    c.name().to_owned(),
                    json!({"apparent_bytes": s.apparent, "physical_bytes": s.physical}),
                )
            })
            .collect();
        json!({
            "path": self.path,
            "lock": self.lock.name(),
            "units": self.units,
            "multi_version_units": self.multi_version_units,
            "reclaimable": self.reclaim.to_json(),
            "pinned": self.pinned.to_json(),
            "too_young": self.too_young.to_json(),
            "unclassified": self.unclassified.to_json(),
            "abandoned_incremental": self.abandoned.to_json(),
            "unit_locked": self.unit_locked.to_json(),
            "deleted": self.deleted.to_json(),
            "categories": categories,
            "error": self.error,
        })
    }
}

pub(crate) struct TargetReport {
    pub(crate) path: PathBuf,
    pub(crate) profiles: Vec<ProfileReport>,
    pub(crate) skipped_locked: bool,
    pub(crate) error: Option<String>,
}

impl TargetReport {
    pub(crate) fn reclaim(&self) -> Bucket {
        self.sum(|p| p.reclaim)
    }

    pub(crate) fn deleted(&self) -> Bucket {
        self.sum(|p| p.deleted)
    }

    fn sum(&self, pick: impl Fn(&ProfileReport) -> Bucket) -> Bucket {
        let mut total = Bucket::default();
        for p in &self.profiles {
            total.merge(pick(p));
        }
        total
    }

    fn categories(&self) -> Breakdown {
        let mut total = Breakdown::new();
        for p in &self.profiles {
            for (c, s) in &p.categories {
                total.entry(*c).or_default().add(*s);
            }
        }
        total
    }

    fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "reclaimable": self.reclaim().to_json(),
            "deleted": self.deleted().to_json(),
            "skipped_locked": self.skipped_locked,
            "profiles": self.profiles.iter().map(ProfileReport::to_json).collect::<Vec<_>>(),
            "error": self.error,
        })
    }
}

/// What a run does with the versions that it reports.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Report,
    Delete,
}

pub(crate) fn render_json(targets: &[TargetReport], mode: Mode) -> String {
    let total = total_of(targets, TargetReport::reclaim);
    let deleted = total_of(targets, TargetReport::deleted);
    let doc = json!({
        "mode": if mode == Mode::Delete { "delete" } else { "report" },
        "targets": targets.iter().map(TargetReport::to_json).collect::<Vec<_>>(),
        "total_reclaimable": total.to_json(),
        "total_deleted": deleted.to_json(),
    });
    format!("{doc:#}")
}

fn total_of(targets: &[TargetReport], pick: fn(&TargetReport) -> Bucket) -> Bucket {
    let mut sum = Bucket::default();
    for t in targets {
        sum.merge(pick(t));
    }
    sum
}

fn gib(bytes: u64) -> String {
    format!("{}.{:02}", bytes / GIB, (bytes % GIB) * 100 / GIB)
}

fn both(size: Size) -> String {
    format!(
        "{} GiB apparent, {} GiB physical",
        gib(size.apparent),
        gib(size.physical)
    )
}

pub(crate) fn render_text(targets: &[TargetReport], mode: Mode) -> String {
    let mut out = String::new();
    for t in targets {
        render_target(&mut out, t);
    }
    let reclaim = total_of(targets, TargetReport::reclaim);
    let _ = writeln!(
        out,
        "total reclaimable: {} versions, {}",
        reclaim.versions,
        both(reclaim.size)
    );
    if mode == Mode::Delete {
        let deleted = total_of(targets, TargetReport::deleted);
        let _ = writeln!(
            out,
            "total deleted: {} versions, {}",
            deleted.versions,
            both(deleted.size)
        );
    }
    out
}

fn render_target(out: &mut String, t: &TargetReport) {
    let reclaim = t.reclaim();
    let _ = writeln!(
        out,
        "{}: reclaimable {} versions, {}",
        t.path.display(),
        reclaim.versions,
        both(reclaim.size)
    );
    if t.skipped_locked {
        let _ = writeln!(out, "  skipped: a profile lock is held");
    }
    if let Some(e) = &t.error {
        let _ = writeln!(out, "  error: {e}");
    }
    for (category, size) in t.categories() {
        let _ = writeln!(out, "  {:<17} {}", category.name(), both(size));
    }
    for p in &t.profiles {
        render_profile(out, p);
    }
}

fn render_profile(out: &mut String, p: &ProfileReport) {
    let _ = writeln!(
        out,
        "  profile {}: lock {}, {} units ({} with several versions), reclaim {} versions, pinned {}, too young {}, unclassified {}",
        p.path.display(),
        p.lock.name(),
        p.units,
        p.multi_version_units,
        p.reclaim.versions,
        p.pinned.versions,
        p.too_young.versions,
        p.unclassified.versions
    );
    if p.abandoned.versions > 0 {
        let _ = writeln!(
            out,
            "    {} incremental states without a unit, {}",
            p.abandoned.versions,
            both(p.abandoned.size)
        );
    }
    if p.deleted.versions > 0 || p.unit_locked.versions > 0 {
        let _ = writeln!(
            out,
            "    deleted {} versions, {}; unit lock busy {}",
            p.deleted.versions,
            both(p.deleted.size),
            p.unit_locked.versions
        );
    }
    if let Some(e) = &p.error {
        let _ = writeln!(out, "    error: {e}");
    }
}
