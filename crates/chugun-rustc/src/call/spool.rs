//! One file per wrapper call under `CHUGUN_SPOOL`. A tool that checks the cache against a fresh
//! run reads the entries. A damaged or foreign file never parses.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
const MAX_ENTRY_BYTES: usize = 1 << 20;
const MAX_STDERR_BYTES: usize = 256 << 10;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Hit,
    Miss,
    Failed,
}

/// An input that the key covers, by token path and hex digest.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileFact {
    pub path: String,
    pub digest: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub v: u32,
    pub label: String,
    pub k1: String,
    pub outcome: Outcome,
    pub exit: Option<i32>,
    pub argv: Vec<String>,
    pub files: Vec<FileFact>,
    pub stderr: String,
}

impl Entry {
    /// # Errors
    /// Returns an error when the entry cannot be written as JSON.
    pub fn encode(&self) -> serde_json::Result<Vec<u8>> {
        let mut entry = self.clone();
        entry.stderr = start_of(&entry.stderr, MAX_STDERR_BYTES).to_owned();
        serde_json::to_vec(&entry)
    }

    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_ENTRY_BYTES {
            return None;
        }
        let entry: Self = serde_json::from_slice(bytes).ok()?;
        (entry.v == VERSION).then_some(entry)
    }
}

/// The longest start of `text` that has at most `max` bytes.
fn start_of(text: &str, max: usize) -> &str {
    let end = text.floor_char_boundary(max);
    text.split_at_checked(end).map_or(text, |(start, _)| start)
}

/// The spool directory from the environment. `None` leaves the spool off.
#[must_use]
pub fn dir_from_env() -> Option<PathBuf> {
    std::env::var_os("CHUGUN_SPOOL")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// Writes the entry under a temporary name and renames it, so a reader never sees a short file.
///
/// # Errors
/// Returns an error when the directory or the file cannot be written.
pub fn write(dir: &Path, entry: &Entry) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir)?;
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let stem = format!(
        "{at:020}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let temp = dir.join(format!(".{stem}.tmp"));
    let mut file = fs::File::create(&temp)?;
    file.write_all(&entry.encode()?)?;
    file.sync_all()?;
    fs::rename(&temp, dir.join(format!("{stem}.json")))
}

/// Every entry of the directory that parses, oldest first. A name starts with the time.
#[must_use]
pub fn read_dir(dir: &Path) -> Vec<Entry> {
    let Ok(listing) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = listing
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|p| Entry::parse(&fs::read(p).ok()?))
        .collect()
}

/// `chugun spool <dir>`: one line per entry.
pub fn main(args: &[String]) -> ExitCode {
    let [dir] = args else {
        eprintln!("usage: chugun spool <dir>");
        return ExitCode::from(2);
    };
    for e in read_dir(Path::new(dir)) {
        let exit = e.exit.map_or("-".to_owned(), |c| c.to_string());
        println!(
            "{} {:?} exit={exit} files={} k1={}",
            e.label,
            e.outcome,
            e.files.len(),
            e.k1
        );
    }
    ExitCode::SUCCESS
}
