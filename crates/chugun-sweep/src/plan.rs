use std::collections::{HashMap, HashSet};
use std::ptr;
use std::time::{Duration, SystemTime};

use crate::scan::Version;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verdict {
    Newest,
    Unclassified,
    Pinned,
    TooYoung,
    Reclaim,
}

pub(crate) struct Plan<'a> {
    /// Each version with its verdict, in the order of the input.
    pub(crate) judged: Vec<(&'a Version, Verdict)>,
    pub(crate) units: usize,
    pub(crate) multi_version_units: usize,
}

type ByFingerprint<'a> = HashMap<u64, Vec<&'a Version>>;

pub(crate) fn plan(versions: &[Version], min_age: Duration, now: SystemTime) -> Plan<'_> {
    let mut by_fingerprint = ByFingerprint::new();
    for v in versions {
        if let Some(id) = &v.identity {
            by_fingerprint.entry(id.fingerprint).or_default().push(v);
        }
    }
    let mut groups: HashMap<String, Vec<&Version>> = HashMap::new();
    let mut classified = Versions::default();
    for v in versions {
        if let Some(key) = group_key(&by_fingerprint, v) {
            groups.entry(key).or_default().push(v);
            classified.insert(v);
        }
    }
    let newest: Vec<&Version> = groups
        .values()
        .filter_map(|members| members.iter().max_by_key(|v| (v.mtime, &v.hash)).copied())
        .collect();
    let needed = needed(&newest, &by_fingerprint);
    let mut kept = Versions::default();
    for v in newest {
        kept.insert(v);
    }
    let verdict = |v: &Version| {
        let age = now.duration_since(v.mtime).unwrap_or(Duration::ZERO);
        if !classified.contains(v) {
            Verdict::Unclassified
        } else if kept.contains(v) {
            Verdict::Newest
        } else if needed.contains(v) {
            Verdict::Pinned
        } else if age < min_age {
            Verdict::TooYoung
        } else {
            Verdict::Reclaim
        }
    };
    Plan {
        judged: versions.iter().map(|v| (v, verdict(v))).collect(),
        units: groups.len(),
        multi_version_units: groups.values().filter(|m| m.len() > 1).count(),
    }
}

/// A set of versions of one scan. The place in memory tells two versions apart.
#[derive(Default)]
struct Versions(HashSet<*const Version>);

impl Versions {
    /// False when the set has the version already.
    fn insert(&mut self, version: &Version) -> bool {
        self.0.insert(ptr::from_ref(version))
    }

    fn contains(&self, version: &Version) -> bool {
        self.0.contains(&ptr::from_ref(version))
    }
}

/// The fingerprint of a build script run unit has constant key fields. Its
/// variant comes from the build script compile unit it depends on.
fn group_key(by_fingerprint: &ByFingerprint<'_>, v: &Version) -> Option<String> {
    let id = v.identity.as_ref()?;
    let mut key = format!("{}\0{}\0{}", v.pkg, id.stem, id.key);
    if id.stem.starts_with("run-") {
        for dep in &id.deps {
            let dep_id = by_fingerprint.get(dep)?.first()?.identity.as_ref()?;
            key.push('\0');
            key.push_str(&dep_id.stem);
            key.push('\0');
            key.push_str(&dep_id.key);
        }
    }
    Some(key)
}

/// A kept unit records the fingerprints of its dependencies. Removing an
/// older dependency version that a kept unit still names would force a rebuild.
/// The walk goes through every version that a newest version needs, also
/// through an unclassified one, which stays and names its own dependencies.
fn needed(newest: &[&Version], by_fingerprint: &ByFingerprint<'_>) -> Versions {
    let mut work = newest.to_vec();
    let mut seen = Versions::default();
    while let Some(v) = work.pop() {
        let deps = v.identity.iter().flat_map(|id| &id.deps);
        for dep in deps.filter_map(|dep| by_fingerprint.get(dep)).flatten() {
            if seen.insert(dep) {
                work.push(dep);
            }
        }
    }
    seen
}
