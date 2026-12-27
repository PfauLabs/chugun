use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::{Value, json};

use crate::plan::{Cap, Reason};
use crate::size::Size;

const GIB: u64 = 1 << 30;

/// What a reclaimed blob was: an output of a deleted record, a captured diagnostic, or an
/// object that no record named.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Kind {
    Role(String),
    Diagnostics,
    Orphan,
    /// A private clone of a binary for a test run.
    Exec,
}

impl Kind {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Kind::Role(role) => role,
            Kind::Diagnostics => "diagnostics",
            Kind::Orphan => "orphan",
            Kind::Exec => "exec",
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Bucket {
    pub count: usize,
    pub size: Size,
}

impl Bucket {
    pub fn add(&mut self, size: Size) {
        self.count += 1;
        self.size.add(size);
    }
}

#[derive(Debug)]
pub(crate) struct Report {
    pub apply: bool,
    pub store_before: Size,
    pub store_after: Option<Size>,
    pub records: BTreeMap<Reason, Bucket>,
    pub reclaimed: BTreeMap<Kind, Bucket>,
    pub stale: Bucket,
    pub leased: usize,
    pub rooted: usize,
    pub targets: usize,
    pub unreadable_records: usize,
    pub opaque_records: usize,
    /// Exec directories and manifests that wait for the next collection.
    pub postponed: usize,
    pub cap: Option<CapReport>,
}

/// The inputs of the eviction: the limits, the physical bytes that the remaining records
/// hold, the free bytes of the volume after the sweep, and the bytes to free.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CapReport {
    pub cap: Cap,
    pub usage: u64,
    pub free: u64,
    pub need: u64,
}

impl Report {
    #[must_use]
    pub fn new(apply: bool) -> Self {
        Self {
            apply,
            store_before: Size::default(),
            store_after: None,
            records: BTreeMap::new(),
            reclaimed: BTreeMap::new(),
            stale: Bucket::default(),
            leased: 0,
            rooted: 0,
            targets: 0,
            unreadable_records: 0,
            opaque_records: 0,
            postponed: 0,
            cap: None,
        }
    }

    #[must_use]
    pub fn reclaimed_total(&self) -> Bucket {
        let mut total = Bucket::default();
        for bucket in self.reclaimed.values() {
            total.count += bucket.count;
            total.size.add(bucket.size);
        }
        total
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let size = |s: Size| json!({"apparent_bytes": s.apparent, "physical_bytes": s.physical});
        let bucket = |b: &Bucket| json!({"count": b.count, "apparent_bytes": b.size.apparent, "physical_bytes": b.size.physical});
        let reclaimed: serde_json::Map<String, Value> = self
            .reclaimed
            .iter()
            .map(|(k, b)| (k.name().to_owned(), bucket(b)))
            .collect();
        let records: serde_json::Map<String, Value> = self
            .records
            .iter()
            .map(|(r, b)| (reason_name(*r).to_owned(), json!(b.count)))
            .collect();
        json!({
            "mode": if self.apply { "delete" } else { "report" },
            "store_before": size(self.store_before),
            "store_after": self.store_after.map(size),
            "records": records,
            "reclaimed": reclaimed,
            "reclaimed_total": bucket(&self.reclaimed_total()),
            "stale_staging": bucket(&self.stale),
            "leased_keys": self.leased,
            "rooted_keys": self.rooted,
            "targets": self.targets,
            "unreadable_records": self.unreadable_records,
            "opaque_records": self.opaque_records,
            "postponed": self.postponed,
            "blob_sweep_skipped": self.unreadable_records > 0,
            "cap": self.cap.map(|c| json!({
                "store_bytes": c.cap.store,
                "floor_bytes": c.cap.floor,
                "usage_bytes": c.usage,
                "free_bytes": c.free,
                "need_bytes": c.need,
            })),
        })
    }

    #[must_use]
    pub fn to_text(&self) -> String {
        let verb = if self.apply {
            "Deleted"
        } else {
            "Would delete"
        };
        let mut out = String::new();
        let _ = writeln!(out, "store: {}", both(self.store_before));
        for (reason, bucket) in &self.records {
            let _ = writeln!(
                out,
                "{verb} {} {} records",
                bucket.count,
                reason_name(*reason)
            );
        }
        for (kind, bucket) in &self.reclaimed {
            let _ = writeln!(
                out,
                "{verb} {} {} blobs: {}",
                bucket.count,
                kind.name(),
                both(bucket.size)
            );
        }
        let total = self.reclaimed_total();
        let _ = writeln!(
            out,
            "{verb} {} blobs in all: {}",
            total.count,
            both(total.size)
        );
        if self.stale.count > 0 {
            let _ = writeln!(
                out,
                "{verb} {} stale staging entries: {}",
                self.stale.count,
                both(self.stale.size)
            );
        }
        let _ = writeln!(
            out,
            "held: {} keys by live sessions, {} keys by {} target directories",
            self.leased, self.rooted, self.targets
        );
        if let Some(c) = self.cap {
            let _ = writeln!(
                out,
                "cap {} GiB, floor {} GiB: records hold {} GiB, {} GiB free after the sweep, {} GiB to evict",
                gib(c.cap.store),
                gib(c.cap.floor),
                gib(c.usage),
                gib(c.free),
                gib(c.need)
            );
        }
        if self.opaque_records > 0 {
            let _ = writeln!(
                out,
                "{} files are not records of this format: their blobs are held",
                self.opaque_records
            );
        }
        if self.unreadable_records > 0 {
            let _ = writeln!(
                out,
                "{} record files could not be read: the blob sweep and the eviction were skipped",
                self.unreadable_records
            );
        }
        if self.postponed > 0 {
            let _ = writeln!(
                out,
                "{} test binaries and lists of units wait for the next collection, because builds were busy",
                self.postponed
            );
        }
        if let Some(after) = self.store_after {
            let _ = writeln!(out, "store after: {}", both(after));
        } else {
            let _ = writeln!(
                out,
                "Nothing was deleted. Run with --delete --yes to delete."
            );
        }
        out
    }
}

fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::Superseded => "superseded",
        Reason::Expired => "expired",
        Reason::Evicted => "evicted",
    }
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
