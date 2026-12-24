use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chugun_action::digest::{K1, K2};
use chugun_action::record::Record;
use chugun_action::retention::superseded;
use chugun_action::worktree::{Held, older};
use chugun_store::ContentKey;

/// A record file whose stamp is this much later than its creation was hit at least once. A
/// publish writes the file within this time of the creation of the record.
pub(crate) const HIT_MARGIN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Reason {
    Superseded,
    Expired,
    Evicted,
}

/// The size limit of the store and the free space that the disk keeps. Above either limit a
/// collection evicts records, least recently used first, until both hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cap {
    /// Physical bytes of the store.
    pub store: u64,
    /// Free bytes of the volume that holds the store.
    pub floor: u64,
}

/// The last use of a record. Every record that was never hit comes before every record that
/// was, so a record without a hit goes first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum LastUse {
    Created(SystemTime),
    Hit(SystemTime),
}

impl LastUse {
    #[must_use]
    pub fn of(record: &Record, stamp: SystemTime) -> Self {
        let created = UNIX_EPOCH + Duration::from_nanos(record.created_ns);
        if stamp.duration_since(created).is_ok_and(|d| d >= HIT_MARGIN) {
            Self::Hit(stamp)
        } else {
            Self::Created(created)
        }
    }

    #[must_use]
    pub fn time(self) -> SystemTime {
        match self {
            Self::Created(at) | Self::Hit(at) => at,
        }
    }
}

/// One file of the record directory.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Entry<'a> {
    /// `K2` covers `K1`, so it names one record.
    Record(K2),
    Opaque(&'a Path),
}

/// One file that holds blobs: a record, or a file that is not a record of this format.
pub(crate) struct Holder<'a> {
    pub id: Entry<'a>,
    /// `None` when the key is not known. Such a holder is never evicted.
    pub k1: Option<K1>,
    pub blobs: Vec<ContentKey>,
    /// A unit in a target directory came from the holder.
    pub in_use: bool,
    pub last_use: LastUse,
}

/// The bytes that an eviction has to free.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Need {
    /// Bytes of the store above its cap.
    pub cap: u64,
    /// Free bytes that the volume lacks.
    pub floor: u64,
}

/// The holders to evict, until the blobs that no remaining holder names add up to the need.
/// The holders that no target directory uses go first, and in each part the least recently used
/// ones. A holder whose key a lease holds stays.
///
/// A target directory has clones of the blobs of its holders, so the disk gets no space from
/// them. Only the cap evicts such a holder, never the floor.
#[must_use]
pub(crate) fn evict<'a>(
    holders: &[Holder<'a>],
    sizes: &BTreeMap<ContentKey, u64>,
    leased: &BTreeSet<K1>,
    need: Need,
) -> Vec<Entry<'a>> {
    let mut refs: BTreeMap<ContentKey, usize> = BTreeMap::new();
    for blob in holders.iter().flat_map(|h| &h.blobs) {
        *refs.entry(*blob).or_default() += 1;
    }
    let mut order: Vec<&Holder> = holders
        .iter()
        .filter(|h| h.k1.is_some_and(|k| !leased.contains(&k)))
        .collect();
    order.sort_by_key(|h| (h.in_use, h.last_use));
    let mut freed = 0u64;
    let mut out = Vec::new();
    for holder in order {
        let wanted = if holder.in_use {
            need.cap
        } else {
            need.cap.max(need.floor)
        };
        if freed >= wanted {
            continue;
        }
        for blob in &holder.blobs {
            if let Some(count) = refs.get_mut(blob) {
                *count -= 1;
                if *count == 0 {
                    freed = freed.saturating_add(sizes.get(blob).copied().unwrap_or(0));
                }
            }
        }
        out.push(holder.id);
    }
    out
}

pub(crate) struct Inputs<'a> {
    pub records: &'a [Record],
    pub stamps: &'a BTreeMap<K2, SystemTime>,
    pub held: &'a Held,
    pub leased: &'a BTreeSet<K1>,
    pub now: SystemTime,
    pub keep: Duration,
}

/// True when a target directory protects the record. An executable that a newer one replaces
/// goes at once, because no other compile reads it.
#[must_use]
pub(crate) fn protects(held: &Held, record: &Record) -> bool {
    held.current.contains(&record.k2) || record.group.is_none() && held.recent.contains(&record.k2)
}

/// The records to delete among those that no lease and no target directory protects: the
/// superseded ones, and the ones that nothing used for `keep`.
#[must_use]
pub(crate) fn plan(inputs: &Inputs<'_>) -> Vec<(K2, Reason)> {
    let live = |r: &Record| protects(inputs.held, r) || inputs.leased.contains(&r.k1);
    let mut out: Vec<(K2, Reason)> = superseded(inputs.records, live)
        .into_iter()
        .map(|(_, k2)| (k2, Reason::Superseded))
        .collect();
    let gone: BTreeSet<K2> = out.iter().map(|(k2, _)| *k2).collect();
    let unused = |r: &&Record| {
        let stamp = inputs.stamps.get(&r.k2).copied().unwrap_or(inputs.now);
        older(LastUse::of(r, stamp).time(), inputs.now, inputs.keep)
    };
    out.extend(
        inputs
            .records
            .iter()
            .filter(|r| !live(r) && !gone.contains(&r.k2))
            .filter(unused)
            .map(|r| (r.k2, Reason::Expired)),
    );
    out
}
