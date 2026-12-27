//! The roots of store collection. Each target directory has one manifest under
//! `<store>/targets/`. A line names a unit of the directory and the record that the unit came
//! from, oldest first. A unit that stayed out of the store has a line without a record, which
//! releases the record before it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::digest::{Digest, K2};
use crate::error::{Context, Result};
use crate::files::present;
use crate::hit::replace_file;

/// Cargo writes this file into each target directory before the first compile.
const CARGO_TAG: &str = "CACHEDIR.TAG";

#[derive(Clone, Debug)]
pub struct Manifests {
    dir: PathBuf,
}

/// One compile or hit of a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    /// The dep-info file of the unit, relative to the target directory.
    pub unit: String,
    /// `None` when the unit stayed out of the store.
    pub record: Option<K2>,
    pub at: SystemTime,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub file: PathBuf,
    pub target: PathBuf,
    pub uses: Vec<Use>,
    /// The units whose dep-info file is in the target directory.
    pub present: BTreeSet<String>,
    /// The length and the time of the file before it was read.
    pub state: (u64, SystemTime),
}

/// The records that the target directories hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    /// The unit in a target directory came from the record.
    pub current: BTreeSet<K2>,
    /// Another version of the unit took the place of the record a short time ago.
    pub recent: BTreeSet<K2>,
}

impl Manifests {
    #[must_use]
    pub fn new(store: &Path) -> Self {
        Self {
            dir: store.join("targets"),
        }
    }

    /// Records that the unit with the dep-info file `dep_info` came from `record`. The caller
    /// holds the shared store lock, so the collector replaces no manifest between the open and the
    /// write.
    ///
    /// # Errors
    /// Returns an error when the manifest cannot be created or written.
    pub fn record(&self, dep_info: &Path, record: Option<&K2>) -> Result<()> {
        let Some((target, unit)) = split(dep_info) else {
            return Ok(());
        };
        fs::create_dir_all(&self.dir).context(self.dir.display())?;
        let name = Digest::of(target.as_os_str().as_encoded_bytes()).short::<16>();
        let file = self.dir.join(name);
        let mut out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .context(file.display())?;
        let line = line(&Use {
            unit: unit.to_owned(),
            record: record.copied(),
            at: SystemTime::now(),
        });
        let text = if out.metadata().context(file.display())?.len() == 0 {
            format!("{}{line}", header(target))
        } else {
            line
        };
        out.write_all(text.as_bytes()).context(file.display())
    }

    /// The same path in each other target directory that the store knows. A manifest that
    /// another process creates now can have no first line yet, and does not count.
    ///
    /// # Errors
    /// Returns an error when a manifest that exists cannot be read.
    pub fn counterparts(&self, path: &Path) -> Result<Vec<PathBuf>> {
        let Some((target, inside)) =
            target_dir(path).and_then(|t| Some((t, path.strip_prefix(t).ok()?)))
        else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        let listing = present(fs::read_dir(&self.dir)).context(self.dir.display())?;
        for entry in listing.into_iter().flatten() {
            let file = entry.context(self.dir.display())?.path();
            let Some(manifest) = present(fs::File::open(&file)).context(file.display())? else {
                continue;
            };
            let mut first = String::new();
            BufReader::new(manifest)
                .read_line(&mut first)
                .context(file.display())?;
            let other = first.strip_suffix('\n').and_then(parse_header);
            found.extend(other.filter(|o| o != target).map(|o| o.join(inside)));
        }
        Ok(found)
    }

    /// Every manifest that can be read. A line of another shape is skipped.
    #[must_use]
    pub fn read_all(&self) -> Vec<Manifest> {
        let Ok(listing) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        listing
            .flatten()
            .filter_map(|entry| read_manifest(&entry.path()))
            .collect()
    }
}

impl Manifest {
    /// Adds the records that this target directory holds at `now`. A replaced record counts as
    /// recent for `keep`.
    pub fn hold(&self, now: SystemTime, keep: Duration, held: &mut Held) {
        let mut last: BTreeMap<&str, Option<K2>> = BTreeMap::new();
        for used in &self.uses {
            let before = last.insert(&used.unit, used.record).flatten();
            if let Some(before) = before.filter(|b| Some(*b) != used.record)
                && !older(used.at, now, keep)
            {
                held.recent.insert(before);
            }
        }
        let current = last
            .into_iter()
            .filter(|(unit, _)| self.present.contains(*unit));
        held.current
            .extend(current.filter_map(|(_, record)| record));
    }

    /// The manifest without the lines that hold nothing any more. `None` when it needs each line.
    #[must_use]
    pub fn compacted(&self, now: SystemTime, keep: Duration) -> Option<Compacted> {
        let uses = self.needed(now, keep);
        if !uses.is_empty() && uses.len() == self.uses.len() {
            return None;
        }
        let mut text = String::new();
        if !uses.is_empty() {
            text = header(&self.target);
            text.extend(uses.into_iter().map(line));
        }
        Some(Compacted {
            file: self.file.clone(),
            state: self.state,
            text,
        })
    }

    /// The first line of each run of equal lines of a unit, from the last version that `keep`
    /// does not cover any more.
    fn needed(&self, now: SystemTime, keep: Duration) -> Vec<&Use> {
        let mut runs: BTreeMap<&str, Vec<(usize, &Use)>> = BTreeMap::new();
        for (i, used) in self.uses.iter().enumerate() {
            let run = runs.entry(&used.unit).or_default();
            if run.last().is_none_or(|(_, l)| l.record != used.record) {
                run.push((i, used));
            }
        }
        let mut lines: Vec<(usize, &Use)> = Vec::new();
        for (unit, run) in runs {
            let old = run.iter().take_while(|(_, u)| older(u.at, now, keep));
            let first = old.count().saturating_sub(1);
            // Without its file, a unit holds only the versions that another one replaced.
            if self.present.contains(unit) || run.len() - first > 1 {
                lines.extend(run.into_iter().skip(first));
            }
        }
        lines.sort_by_key(|(i, _)| *i);
        lines.into_iter().map(|(_, used)| used).collect()
    }
}

/// The shorter text of a manifest. It is empty when no line is left.
pub struct Compacted {
    file: PathBuf,
    state: (u64, SystemTime),
    text: String,
}

impl Compacted {
    /// Gives the file the text, or removes it. The caller holds the exclusive store lock. A file that
    /// got a line since it was read stays for the next collection.
    ///
    /// # Errors
    /// Returns an error when the file cannot be examined, replaced or removed.
    pub fn place(&self) -> Result<()> {
        let now = present(state_of(&self.file)).context(self.file.display())?;
        if now != Some(self.state) {
            return Ok(());
        }
        if self.text.is_empty() {
            return fs::remove_file(&self.file).context(self.file.display());
        }
        replace_file(&self.file, self.text.as_bytes())
    }
}

fn state_of(file: &Path) -> io::Result<(u64, SystemTime)> {
    let meta = fs::metadata(file)?;
    Ok((meta.len(), meta.modified()?))
}

/// True when `at` is at least `keep` before `now`.
#[must_use]
pub fn older(at: SystemTime, now: SystemTime, keep: Duration) -> bool {
    now.duration_since(at).is_ok_and(|age| age >= keep)
}

/// The target directory of Cargo that holds `path`.
#[must_use]
pub fn target_dir(path: &Path) -> Option<&Path> {
    path.ancestors().find(|a| a.join(CARGO_TAG).is_file())
}

/// The target directory of a dep-info file, and the path of the file in it. Without a tag of
/// Cargo, the directory of the file stands for the target directory. `None` when a line of a
/// manifest cannot hold the paths.
fn split(dep_info: &Path) -> Option<(&Path, &str)> {
    let dir = dep_info.parent()?;
    let target = target_dir(dir).unwrap_or(dir);
    let unit = dep_info.strip_prefix(target).ok()?.to_str()?;
    let fits = |text: &str| !text.contains('\n');
    (fits(unit) && target.to_str().is_some_and(fits)).then_some((target, unit))
}

fn header(target: &Path) -> String {
    format!("# {}\n", target.display())
}

fn parse_header(line: &str) -> Option<PathBuf> {
    line.strip_prefix("# ").map(PathBuf::from)
}

fn line(used: &Use) -> String {
    let at = used
        .at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs());
    let record = used
        .record
        .map_or_else(|| "-".to_owned(), |k2| k2.to_string());
    format!("{at} {record} {}\n", used.unit)
}

fn parse(line: &str) -> Option<Use> {
    let mut parts = line.splitn(3, ' ');
    let (at, record, unit) = (parts.next()?, parts.next()?, parts.next()?);
    Some(Use {
        unit: unit.to_owned(),
        record: match record {
            "-" => None,
            hex => Some(K2(Digest::from_hex(hex)?)),
        },
        at: UNIX_EPOCH.checked_add(Duration::from_secs(at.parse().ok()?))?,
    })
}

fn read_manifest(file: &Path) -> Option<Manifest> {
    let state = state_of(file).ok()?;
    let text = fs::read_to_string(file).ok()?;
    let (first, rest) = text.split_once('\n')?;
    let target = parse_header(first)?;
    let uses: Vec<Use> = rest.lines().filter_map(parse).collect();
    let units: BTreeSet<&str> = uses.iter().map(|u| u.unit.as_str()).collect();
    let present = units
        .into_iter()
        .filter(|unit| target.join(unit).exists())
        .map(str::to_owned)
        .collect();
    Some(Manifest {
        file: file.to_path_buf(),
        target,
        uses,
        present,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600;

    fn k2(name: &str) -> K2 {
        K2(Digest::of(name.as_bytes()))
    }

    fn manifest(now: SystemTime, uses: &[(&str, Option<&str>, u64)], present: &[&str]) -> Manifest {
        Manifest {
            file: PathBuf::new(),
            target: PathBuf::new(),
            uses: uses
                .iter()
                .map(|(unit, record, age)| Use {
                    unit: (*unit).to_owned(),
                    record: record.map(k2),
                    at: now - Duration::from_secs(age * DAY),
                })
                .collect(),
            present: present.iter().map(|p| (*p).to_owned()).collect(),
            state: (0, UNIX_EPOCH),
        }
    }

    fn held(m: &Manifest, now: SystemTime) -> Held {
        let mut held = Held::default();
        m.hold(now, Duration::from_secs(3 * DAY), &mut held);
        held
    }

    #[test]
    fn a_unit_holds_its_version_and_for_a_time_the_one_before() {
        let now = SystemTime::now();
        let m = manifest(
            now,
            &[
                ("a", Some("a1"), 40),
                ("b", Some("b1"), 40),
                ("a", Some("a2"), 9),
                ("a", None, 1),
                ("gone", Some("gone"), 0),
                ("b", Some("b1"), 0),
            ],
            &["a", "b"],
        );
        let expected = Held {
            current: BTreeSet::from([k2("b1")]),
            recent: BTreeSet::from([k2("a2")]),
        };
        assert_eq!(held(&m, now), expected);
    }

    #[test]
    fn a_compaction_changes_nothing_that_is_held_now_or_later() {
        let now = SystemTime::now();
        let keep = Duration::from_secs(3 * DAY);
        let mut uses = Vec::new();
        for (i, name) in ["1", "2", "2", "-", "1", "3", "3"].iter().enumerate() {
            for unit in ["a", "b", "gone"] {
                let age = 7 - u64::try_from(i).unwrap();
                uses.push((unit, (*name != "-").then_some(*name), age));
            }
        }
        for cut in 0..=uses.len() {
            let before = manifest(now, &uses[..cut], &["a", "b"]);
            let after = Manifest {
                uses: before.needed(now, keep).into_iter().cloned().collect(),
                ..before.clone()
            };
            for later in 0..5 {
                let then = now + Duration::from_secs(later * DAY);
                assert_eq!(held(&before, then), held(&after, then), "{cut} {later}");
            }
        }
    }

    #[test]
    fn a_manifest_that_got_a_line_since_the_scan_stays() {
        let store = tempfile::tempdir().unwrap();
        let dep_info = store.path().join("debug/deps/a.d");
        fs::create_dir_all(dep_info.parent().unwrap()).unwrap();
        fs::write(&dep_info, "").unwrap();
        let manifests = Manifests::new(store.path());
        let use_now = |name: &str| manifests.record(&dep_info, Some(&k2(name))).unwrap();
        let shorter = || {
            let found = manifests.read_all().pop().unwrap();
            found.compacted(SystemTime::now(), Duration::ZERO)
        };
        use_now("1");
        assert!(shorter().is_none());
        use_now("2");
        let late = shorter().unwrap();
        use_now("3");
        late.place().unwrap();
        let uses = |count| assert_eq!(manifests.read_all().pop().unwrap().uses.len(), count);
        uses(3);
        shorter().unwrap().place().unwrap();
        uses(1);
        fs::remove_file(&dep_info).unwrap();
        let gone = shorter().unwrap();
        gone.place().unwrap();
        assert!(manifests.read_all().is_empty());
        gone.place().unwrap();
    }

    #[test]
    fn a_line_reads_back_and_a_unit_name_can_hold_spaces() {
        let used = Use {
            unit: "debug/deps/my crate.d".into(),
            record: Some(k2("x")),
            at: UNIX_EPOCH + Duration::from_secs(5),
        };
        assert_eq!(parse(line(&used).trim_end()), Some(used));
        assert_eq!(parse("not a line"), None);
    }
}
