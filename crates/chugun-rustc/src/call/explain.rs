//! `chugun explain <crate>`: what the store knows about a crate, and why its last compile could
//! not use an earlier record. It reads only the log, the records and the lineage, so a build
//! pays nothing for it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chugun_action::digest::Digest;
use chugun_action::error::Result;
use chugun_action::record::{Read, Record};
use chugun_action::services::Services;

use crate::lineage::{Lineage, stem};
use crate::macros::observe;

const EVENTS: usize = 8;
const CHANGES: usize = 12;

pub fn main(args: &[String]) -> ExitCode {
    let [name] = args else {
        eprintln!("Usage: chugun explain <crate>");
        return ExitCode::from(2);
    };
    match report(&name.replace('-', "_")) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun explain: {e}");
            ExitCode::FAILURE
        }
    }
}

fn report(name: &str) -> Result<String> {
    let services = Services::open()?;
    let log = services.log().text();
    let now = SystemTime::now();
    let mut out = String::new();
    let events = last_events(&log, name, now);
    if events.is_empty() {
        let _ = writeln!(out, "The log has no compile of {name}.");
    } else {
        let _ = writeln!(out, "Last compiles of {name}:");
        out.extend(events);
    }
    let mut units: BTreeMap<String, Vec<Record>> = BTreeMap::new();
    for record in services.actions.scan().records {
        if record.label == name
            && let Some(unit) = unit_of(&record)
        {
            units.entry(unit).or_default().push(record);
        }
    }
    let lineage = Lineage::new(&services);
    for (unit, records) in &mut units {
        records.sort_by_key(|r| std::cmp::Reverse(r.created_ns));
        let noun = if records.len() == 1 {
            "record"
        } else {
            "records"
        };
        let _ = writeln!(out, "\n{unit}: {} {noun}", records.len());
        for [new, old] in records.array_windows() {
            let _ = writeln!(
                out,
                "  The record of {} could not use the one of {}:",
                ago(created(new), now),
                ago(created(old), now)
            );
            let changes = differences(old, new, &lineage);
            for change in changes.iter().take(CHANGES) {
                let _ = writeln!(out, "    {change}");
            }
            if changes.len() > CHANGES {
                let _ = writeln!(out, "    and {} more", changes.len() - CHANGES);
            }
        }
    }
    if units.len() > 1 {
        let _ = writeln!(
            out,
            "\nCargo gives a unit another name when its features, its profile, its flags or the \
             version of a dependency differ. Units with different names never share a record."
        );
    }
    Ok(out)
}

fn last_events(log: &str, name: &str, now: SystemTime) -> Vec<String> {
    let label = format!("label={name}");
    let mut events: Vec<String> = log
        .lines()
        .rev()
        .filter_map(|line| {
            let mut words = line.splitn(5, ' ');
            let (at, _, event) = (words.next()?, words.next()?, words.next()?);
            let detail = (words.next()? == label).then(|| words.next().unwrap_or_default())?;
            let at = UNIX_EPOCH.checked_add(Duration::from_millis(at.parse().ok()?))?;
            // The detail of a hit is its key, which tells a person nothing.
            let detail = if event == "hit" { "" } else { detail };
            let line = format!("  {}: {event} {detail}", ago(at, now));
            Some(format!("{}\n", line.trim_end()))
        })
        .take(EVENTS)
        .collect();
    events.reverse();
    events
}

fn created(record: &Record) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(record.created_ns)
}

fn ago(at: SystemTime, now: SystemTime) -> String {
    let seconds = now.duration_since(at).map_or(0, |d| d.as_secs());
    match seconds {
        0..60 => format!("{seconds} s ago"),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86400),
    }
}

/// The name that Cargo gave the unit, from its dep-info file.
fn unit_of(record: &Record) -> Option<String> {
    let mut outputs = record.outputs.iter();
    let dep_info = outputs.find(|o| o.role.as_str() == "dep-info")?;
    stem(Path::new(&dep_info.name))
}

/// Each input that differs, as a sentence.
fn differences(old: &Record, new: &Record, lineage: &Lineage) -> Vec<String> {
    if old.kind != new.kind {
        return vec!["Another version of chugun made it.".to_owned()];
    }
    if old.tool != new.tool {
        return vec![format!("rustc differs: {}, now {}.", old.tool, new.tool)];
    }
    let mut out = changed(&dependencies(old, lineage), &dependencies(new, lineage));
    out.extend(changed(&reads(old), &reads(new)));
    if out.is_empty() {
        // The store keeps the dependencies of libraries only.
        let dependency = if new.group.is_some() {
            "A dependency, the"
        } else {
            "The"
        };
        out.push(format!(
            "{dependency} flags, the path of the sources, a native library or a variable that \
             Cargo sets differs."
        ));
    }
    out
}

fn changed(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> Vec<String> {
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    names
        .into_iter()
        .filter_map(|name| match (old.get(name), new.get(name)) {
            (Some(a), Some(b)) if a == b => None,
            (Some(_), Some(_)) => Some(format!("{name} changed.")),
            (None, _) => Some(format!("{name} is a new input.")),
            (_, None) => Some(format!("{name} is no input any more.")),
        })
        .collect()
}

fn dependencies(record: &Record, lineage: &Lineage) -> BTreeMap<String, String> {
    let digests = record.outputs.iter().map(|o| o.blob.0.to_hex());
    let found = digests
        .filter_map(|hex| Digest::from_hex(&hex))
        .find_map(|digest| lineage.dependencies(&digest))
        .unwrap_or_default();
    found
        .into_iter()
        .map(|d| {
            let stem = stem(Path::new(&d.file)).unwrap_or(d.file);
            let name = stem
                .rsplit_once('-')
                .map_or(stem.as_str(), |(name, _)| name);
            let name = name.strip_prefix("lib").unwrap_or(name);
            (format!("The dependency {name}"), d.digest.to_string())
        })
        .collect()
}

/// The reads by what they ask, with the answer.
fn reads(record: &Record) -> BTreeMap<String, String> {
    record
        .reads
        .iter()
        .filter_map(|read| match read {
            Read::File { path, digest } => Some((format!("The file {path}"), digest.to_string())),
            Read::Absent { path } => Some((format!("The file {path}"), "absent".to_owned())),
            Read::Env { name, digest } => {
                Some((format!("The variable {}", name.0), digest.to_text()))
            }
            Read::Roots { digest, .. } => {
                Some(("The path of the worktree".to_owned(), digest.to_string()))
            }
            Read::Derived { spec, digest } => Some((derived(&spec.0), digest.to_string())),
            Read::Unique { .. } => None,
        })
        .collect()
}

fn derived(spec: &str) -> String {
    let phrases = [
        (observe::KIND, "The kind of"),
        (observe::LIST, "The list of files in"),
        (observe::ABOVE, "A file in a directory above the one of"),
        (observe::REAL, "The target of the link"),
        (observe::DETAILS, "The size or the time of"),
    ];
    phrases
        .into_iter()
        .find_map(|(kind, phrase)| Some(format!("{phrase} {}", spec.strip_prefix(kind)?)))
        .unwrap_or_else(|| format!("The derived input {spec}"))
}
