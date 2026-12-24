use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chugun_action::digest::Digest;
use chugun_action::files::present;
use chugun_store::{ContentKey, Store, Verify};
use serde::{Deserialize, Serialize};

static TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Verdict {
    Success,
    Failure { exit: i32 },
}

impl Verdict {
    #[must_use]
    pub fn from_exit(code: i32) -> Self {
        if code == 0 {
            Self::Success
        } else {
            Self::Failure { exit: code }
        }
    }

    #[must_use]
    pub fn exit(self) -> i32 {
        match self {
            Self::Success => 0,
            Self::Failure { exit } => exit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Answer {
    pub verdict: Verdict,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Document {
    verdict: Verdict,
    stdout: String,
    stderr: String,
    written: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    Result,
    List,
}

impl Kind {
    fn dir(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::List => "list",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub binary_id: String,
    pub test: String,
    pub classes: Vec<String>,
    pub skips: u32,
}

/// What `chugun test` needs to compute the binary key of a binary that it did not start.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Index {
    pub binary_id: String,
    pub manifest: PathBuf,
    pub out_dir: Option<PathBuf>,
    pub lists: Vec<Vec<String>>,
}

pub(crate) const RETRY_EVERY: u32 = 20;

pub(crate) struct Cache {
    root: PathBuf,
    store: Store,
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!(
        ".tmp-{}-{}",
        process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

impl Cache {
    /// # Errors
    /// Returns an error when the store cannot be opened.
    pub fn open(store_root: &Path) -> io::Result<Self> {
        let store = Store::open(store_root, Verify::Full).map_err(io::Error::other)?;
        let root = store_root.join("tests");
        fs::create_dir_all(&root)?;
        Ok(Self { root, store })
    }

    fn path(&self, kind: Kind, key: &Digest) -> PathBuf {
        let (shard, _) = key.shard();
        self.root
            .join(kind.dir())
            .join(shard)
            .join(format!("{key}.json"))
    }

    fn put_blob(&self, bytes: &[u8]) -> io::Result<ContentKey> {
        let dir = self.root.join("tmp");
        fs::create_dir_all(&dir)?;
        let file = dir.join(format!(
            "blob-{}-{}",
            process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&file, bytes)?;
        let key = self.store.publish(&file);
        // Best effort: the collector removes old temp files.
        let _ = fs::remove_file(&file);
        key.map_err(io::Error::other)
    }

    fn blob(&self, text: &str) -> Option<Vec<u8>> {
        self.store.read(&text.parse().ok()?).ok()
    }

    /// Writes the blobs, then the record under its final name. A reader sees all of it or none.
    ///
    /// # Errors
    /// Returns an error when a blob or the record cannot be written.
    pub fn put(&self, kind: Kind, key: &Digest, result: &Answer) -> io::Result<()> {
        let document = Document {
            verdict: result.verdict,
            stdout: self.put_blob(&result.stdout)?.to_string(),
            stderr: self.put_blob(&result.stderr)?.to_string(),
            written: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        atomic_write(
            &self.path(kind, key),
            &serde_json::to_vec(&document).map_err(io::Error::other)?,
        )
    }

    #[must_use]
    pub fn get(&self, kind: Kind, key: &Digest) -> Option<Answer> {
        let bytes = fs::read(self.path(kind, key)).ok()?;
        let d: Document = serde_json::from_slice(&bytes).ok()?;
        Some(Answer {
            verdict: d.verdict,
            stdout: self.blob(&d.stdout)?,
            stderr: self.blob(&d.stderr)?,
        })
    }

    /// # Errors
    /// Returns an error when the result exists and cannot be removed.
    pub fn remove(&self, kind: Kind, key: &Digest) -> io::Result<()> {
        present(fs::remove_file(self.path(kind, key))).map(|_| ())
    }

    #[must_use]
    pub fn age_secs(&self, kind: Kind, key: &Digest) -> Option<u64> {
        let bytes = fs::read(self.path(kind, key)).ok()?;
        let d: Document = serde_json::from_slice(&bytes).ok()?;
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|n| n.as_secs().saturating_sub(d.written))
    }

    fn mark_path(&self, binary_id: &str, test: &str) -> PathBuf {
        let hex = Digest::of(format!("{binary_id}\0{test}").as_bytes()).to_hex();
        self.root.join("marks").join(format!("{hex}.json"))
    }

    #[must_use]
    pub fn mark(&self, binary_id: &str, test: &str) -> Option<Mark> {
        serde_json::from_slice(&fs::read(self.mark_path(binary_id, test)).ok()?).ok()
    }

    /// # Errors
    /// Returns an error when the mark cannot be written.
    pub fn save_mark(&self, mark: &Mark) -> io::Result<()> {
        atomic_write(
            &self.mark_path(&mark.binary_id, &mark.test),
            &serde_json::to_vec(mark).map_err(io::Error::other)?,
        )
    }

    pub fn clear_mark(&self, binary_id: &str, test: &str) {
        // Best effort: a mark that stays makes the test run plain.
        let _ = fs::remove_file(self.mark_path(binary_id, test));
    }

    /// Records that a test answered under the binary key `set`.
    ///
    /// # Errors
    /// Returns an error when the member file cannot be written.
    pub fn add_member(&self, set: &Digest, test: &str, key: &Digest) -> io::Result<()> {
        let name = Digest::of(test.as_bytes()).to_hex();
        atomic_write(
            &self.root.join("set").join(set.to_hex()).join(name),
            key.to_hex().as_bytes(),
        )
    }

    /// True when each listed test has a member whose result record still exists and holds a
    /// success.
    #[must_use]
    pub fn set_answers(&self, set: &Digest, tests: &[String]) -> bool {
        !tests.is_empty()
            && tests.iter().all(|test| {
                let name = Digest::of(test.as_bytes()).to_hex();
                fs::read_to_string(self.root.join("set").join(set.to_hex()).join(name))
                    .ok()
                    .and_then(|hex| Digest::from_hex(hex.trim()))
                    .and_then(|key| self.get(Kind::Result, &key))
                    .is_some_and(|a| a.verdict == Verdict::Success)
            })
    }

    /// Appends one line to a log of the test cache: `events.log` or `audit.log`.
    pub fn log(&self, file: &str, line: &str) {
        let opened = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(file));
        if let Ok(mut f) = opened {
            // Best effort: the event log is a statistic.
            let _ = writeln!(f, "{line}");
        }
    }

    /// # Errors
    /// Returns an error when the index cannot be written.
    pub fn save_index(&self, binary: &Digest, entry: &Index) -> io::Result<()> {
        let path = self
            .root
            .join("index")
            .join(format!("{}.json", binary.to_hex()));
        let mut merged = self.index(binary).unwrap_or_else(|| entry.clone());
        for list in &entry.lists {
            if !merged.lists.contains(list) {
                merged.lists.push(list.clone());
            }
        }
        merged.manifest.clone_from(&entry.manifest);
        merged.out_dir.clone_from(&entry.out_dir);
        merged.binary_id.clone_from(&entry.binary_id);
        atomic_write(
            &path,
            &serde_json::to_vec(&merged).map_err(io::Error::other)?,
        )
    }

    #[must_use]
    pub fn index(&self, binary: &Digest) -> Option<Index> {
        let path = self
            .root
            .join("index")
            .join(format!("{}.json", binary.to_hex()));
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }
}
