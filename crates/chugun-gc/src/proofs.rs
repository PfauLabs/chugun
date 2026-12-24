use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use chugun_action::digest::{ActionKind, Digest, K1, K2};
use chugun_action::record::{FORMAT_VERSION, Record};
use chugun_action::worktree::Held;
use proptest::collection::vec;
use proptest::prelude::*;

use chugun_store::ContentKey;

use crate::plan::{Entry, Holder, Inputs, LastUse, Need, Reason, evict, plan};

const DAY: u64 = 24 * 3600;

fn key(i: usize) -> K1 {
    K1(Digest::of(&i.to_le_bytes()))
}

fn k2(i: usize) -> K2 {
    K2(Digest::of(&(i + 1000).to_le_bytes()))
}

fn record(i: usize, group: Option<u8>, age_days: u64, now: SystemTime) -> Record {
    let created = now - Duration::from_secs(age_days * DAY);
    Record {
        v: FORMAT_VERSION,
        k1: key(i),
        k2: k2(i),
        tool: String::new(),
        kind: ActionKind("test".into()),
        label: String::new(),
        reads: Vec::new(),
        outputs: Vec::new(),
        stdout_blob: None,
        stderr_blob: None,
        created_ns: u64::try_from(
            created
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        )
        .unwrap(),
        group: group.map(|g| g.to_string()),
    }
}

proptest! {
    /// No record that a lease or a target directory protects is ever planned for deletion. A
    /// superseded record is grouped and not the newest of its group. An expired record had no
    /// use for the time that the user set, and each such record is planned.
    #[test]
    fn the_plan_never_touches_protected_records(
        spec in vec((proptest::option::of(0u8..3), 0u64..30, 0u64..30, any::<bool>()), 0..8),
        current in vec(0usize..8, 0..4),
        recent in vec(0usize..8, 0..4),
        keep in 0u64..20,
    ) {
        let now = SystemTime::now();
        let records: Vec<Record> = spec
            .iter()
            .enumerate()
            .map(|(i, (g, age, _, _))| record(i, *g, *age, now))
            .collect();
        let used = |i: usize| spec[i].1.min(spec[i].2);
        let stamps: BTreeMap<K2, SystemTime> = records
            .iter()
            .enumerate()
            .map(|(i, r)| (r.k2, now - Duration::from_secs(used(i) * DAY)))
            .collect();
        let leased: BTreeSet<K1> = (0..spec.len()).filter(|i| spec[*i].3).map(key).collect();
        let held = Held {
            current: current.into_iter().map(k2).collect(),
            recent: recent.into_iter().map(k2).collect(),
        };
        let doomed: BTreeMap<K2, Reason> = plan(&Inputs {
            records: &records,
            stamps: &stamps,
            held: &held,
            leased: &leased,
            now,
            keep: Duration::from_secs(keep * DAY),
        })
        .into_iter()
        .collect();
        for (i, r) in records.iter().enumerate() {
            let free = !leased.contains(&r.k1)
                && !held.current.contains(&r.k2)
                && (r.group.is_some() || !held.recent.contains(&r.k2));
            let superseded = r.group.is_some()
                && records.iter().any(|o| o.group == r.group
                    && (o.created_ns, o.k2) > (r.created_ns, r.k2));
            let expected = if free && superseded {
                Some(Reason::Superseded)
            } else if free && used(i) >= keep {
                Some(Reason::Expired)
            } else {
                None
            };
            prop_assert_eq!(doomed.get(&r.k2).copied(), expected);
        }
    }

    /// Eviction never takes a holder whose key a lease holds or whose key is unknown. It takes
    /// the holders that no target directory uses first, and in each part the least recently used
    /// ones. It stops only when the blobs that no remaining holder names reach the need, or when
    /// no eligible holder is left. The floor never takes a holder that a target directory uses.
    #[test]
    fn eviction_spares_leases_and_takes_the_least_recent_first(
        spec in vec((proptest::option::of(0usize..6), vec(0u8..6, 0..4), any::<bool>(), 0u64..20, any::<bool>()), 0..10),
        leased in vec(0usize..6, 0..3),
        (cap, floor) in (0u64..40, 0u64..40),
    ) {
        let epoch = SystemTime::UNIX_EPOCH;
        let holders: Vec<Holder<'_>> = spec
            .iter()
            .enumerate()
            .map(|(i, (k, blobs, hit, at, in_use))| Holder {
                id: Entry::Record(k2(i)),
                k1: k.map(key),
                blobs: blobs.iter().map(|b| blob(*b)).collect(),
                in_use: *in_use,
                last_use: if *hit {
                    LastUse::Hit(epoch + Duration::from_secs(*at))
                } else {
                    LastUse::Created(epoch + Duration::from_secs(*at))
                },
            })
            .collect();
        let sizes: BTreeMap<ContentKey, u64> = (0u8..6).map(|b| (blob(b), u64::from(b) + 1)).collect();
        let leased: BTreeSet<K1> = leased.into_iter().map(key).collect();
        let gone: BTreeSet<Entry<'_>> = evict(&holders, &sizes, &leased, Need { cap, floor })
            .into_iter()
            .collect();
        let out: Vec<usize> = (0..holders.len())
            .filter(|i| gone.contains(&holders[*i].id))
            .collect();
        let eligible = |h: &Holder| h.k1.is_some_and(|k| !leased.contains(&k));
        for id in &out {
            prop_assert!(eligible(&holders[*id]));
        }
        let rank = |h: &Holder| (h.in_use, h.last_use);
        let last_gone = out.iter().map(|id| rank(&holders[*id])).max();
        for h in holders.iter().filter(|h| eligible(h) && !gone.contains(&h.id)) {
            prop_assert!(last_gone.is_none_or(|n| rank(h) >= n));
        }
        let named: BTreeSet<ContentKey> = holders
            .iter()
            .filter(|h| !gone.contains(&h.id))
            .flat_map(|h| h.blobs.iter().copied())
            .collect();
        let before: BTreeSet<ContentKey> = holders.iter().flat_map(|h| h.blobs.iter().copied()).collect();
        let freed: u64 = before.difference(&named).map(|b| sizes[b]).sum();
        let left = |in_use: bool| {
            holders.iter().any(|h| eligible(h) && h.in_use == in_use && !gone.contains(&h.id))
        };
        prop_assert!(freed >= cap.max(floor) || !left(false));
        prop_assert!(freed >= cap || !left(true));
        if out.iter().any(|id| holders[*id].in_use) {
            prop_assert!(cap > 0);
        }
    }
}

fn blob(i: u8) -> ContentKey {
    format!("sha256:{i:064x}").parse().unwrap()
}
