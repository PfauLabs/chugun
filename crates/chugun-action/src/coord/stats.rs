use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{Context, Result};
use crate::files::read_if_present;

#[derive(Clone, Copy, Debug)]
pub enum Stat {
    Hit,
    Miss,
    FlightWait(Duration),
    SlotWait(Duration),
    MemoryWait(Duration),
    OrphanWait(Duration),
}

impl Stat {
    fn line(self) -> String {
        match self {
            Self::Hit => "hit".into(),
            Self::Miss => "miss".into(),
            Self::FlightWait(d) => format!("flight-wait {}", d.as_millis()),
            Self::SlotWait(d) => format!("slot-wait {}", d.as_millis()),
            Self::MemoryWait(d) => format!("memory-wait {}", d.as_millis()),
            Self::OrphanWait(d) => format!("orphan-wait {}", d.as_millis()),
        }
    }
}

/// Append-only event lines in `<store>/stats/events`. One `write` call per line keeps the
/// lines whole, so processes need no lock. A total is a sum over lines, and merging two
/// logs is concatenation.
pub struct Stats {
    file: PathBuf,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub counts: BTreeMap<String, u64>,
    pub millis: BTreeMap<String, u64>,
    /// Lines whose time is no number. A kill can cut a line short.
    pub torn: u64,
}

impl Stats {
    #[must_use]
    pub fn new(store: &Path) -> Self {
        Self {
            file: store.join("stats").join("events"),
        }
    }

    /// A counter failure never fails the build.
    pub fn add(&self, stat: Stat) {
        let line = format!("{}\n", stat.line());
        let written = self
            .file
            .parent()
            .is_some_and(|dir| fs::create_dir_all(dir).is_ok())
            && OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file)
                .and_then(|mut f| f.write_all(line.as_bytes()))
                .is_ok();
        if !written {
            eprintln!("chugun: cannot write {}", self.file.display());
        }
    }

    /// # Errors
    /// Returns an error when the counter file exists and cannot be read.
    pub fn totals(&self) -> Result<Totals> {
        let text = read_if_present(&self.file)
            .context(self.file.display())?
            .unwrap_or_default();
        let mut totals = Totals::default();
        for line in text.lines() {
            let (name, millis) = match line.split_once(' ') {
                Some((name, millis)) => (name, Some(millis)),
                None => (line, None),
            };
            *totals.counts.entry(name.to_owned()).or_default() += 1;
            match millis.map(str::parse::<u64>) {
                Some(Ok(millis)) => *totals.millis.entry(name.to_owned()).or_default() += millis,
                Some(Err(_)) => totals.torn += 1,
                None => {}
            }
        }
        Ok(totals)
    }
}
