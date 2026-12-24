use std::collections::BTreeMap;

use crate::digest::{K1, K2};
use crate::record::Record;

/// The records that a newer record of the same group replaces, unless `is_live` says that a
/// live root still references the older one. The newest record of each group always stays.
/// A record without a group never appears in the result.
pub fn superseded(records: &[Record], is_live: impl Fn(&Record) -> bool) -> Vec<(K1, K2)> {
    let mut groups: BTreeMap<&str, Vec<&Record>> = BTreeMap::new();
    for record in records {
        if let Some(group) = &record.group {
            groups.entry(group).or_default().push(record);
        }
    }
    let mut out = Vec::new();
    for members in groups.values_mut() {
        members.sort_by_key(|r| std::cmp::Reverse((r.created_ns, r.k2)));
        out.extend(
            members
                .iter()
                .skip(1)
                .filter(|r| !is_live(r))
                .map(|r| (r.k1, r.k2)),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::{ActionKind, Digest};

    fn record(name: &str, group: Option<&str>, created_ns: u64) -> Record {
        Record {
            v: crate::record::FORMAT_VERSION,
            k1: K1(Digest::of(name.as_bytes())),
            k2: K2(Digest::of(format!("k2-{name}").as_bytes())),
            tool: String::new(),
            kind: ActionKind("test".into()),
            label: name.into(),
            reads: Vec::new(),
            outputs: Vec::new(),
            stdout_blob: None,
            stderr_blob: None,
            created_ns,
            group: group.map(str::to_owned),
        }
    }

    fn labels(records: &[Record], gone: &[(K1, K2)]) -> Vec<String> {
        let mut names: Vec<String> = records
            .iter()
            .filter(|r| gone.contains(&(r.k1, r.k2)))
            .map(|r| r.label.clone())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_newest_record_of_a_group_stays_and_live_ones_are_kept() {
        let records = [
            record("old", Some("app/app/bin:src/debug"), 1),
            record("live", Some("app/app/bin:src/debug"), 2),
            record("new", Some("app/app/bin:src/debug"), 3),
            record("other-profile", Some("app/app/bin:src/release"), 1),
            record("library", None, 0),
        ];
        let gone = superseded(&records, |r| r.label == "live");
        assert_eq!(labels(&records, &gone), ["old"]);
        let gone = superseded(&records, |_| false);
        assert_eq!(labels(&records, &gone), ["live", "old"]);
    }

    #[test]
    fn the_cache_lists_and_removes_superseded_records() {
        let dir = tempfile::tempdir().unwrap();
        let cache = crate::record::ActionCache::new(dir.path().to_path_buf());
        for r in [record("old", Some("g"), 1), record("new", Some("g"), 2)] {
            cache.publish(&r).unwrap();
        }
        let gone = superseded(&cache.scan().records, |_| false);
        for (k1, k2) in &gone {
            cache.remove(k1, k2).unwrap();
        }
        let left: Vec<String> = cache.scan().records.into_iter().map(|r| r.label).collect();
        assert_eq!(left, ["new"]);
    }
}
