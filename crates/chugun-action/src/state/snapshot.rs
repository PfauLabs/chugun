use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chugun_store::os::Stat;

use crate::digest::{Digest, hash_file};
use crate::error::{Context, Error, Result};
use crate::files::{append, present, write_atomic};

/// Why a file cannot be answered for. The file may exist, so this never means absence.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NotAFile,
    DanglingLink,
    Io(io::ErrorKind),
}

impl Refusal {
    /// Stable name for counters.
    #[must_use]
    pub fn name(self) -> String {
        match self {
            Self::NotAFile => "not-a-file".to_owned(),
            Self::DanglingLink => "dangling-link".to_owned(),
            Self::Io(kind) => format!("io-{kind}").replace(' ', "-"),
        }
    }
}

/// The answer to "what does this file hold". An unreadable file is `Refused`, never `Absent`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Have(Digest),
    Absent,
    Refused(Refusal),
}

impl Answer {
    fn of_error(e: &io::Error, path: &Path) -> Self {
        if e.kind() != io::ErrorKind::NotFound {
            return Self::Refused(Refusal::Io(e.kind()));
        }
        match fs::symlink_metadata(path) {
            Err(l) if l.kind() == io::ErrorKind::NotFound => Self::Absent,
            Err(l) => Self::Refused(Refusal::Io(l.kind())),
            Ok(_) => Self::Refused(Refusal::DanglingLink),
        }
    }

    /// The digest, or an error that names the file and the reason.
    ///
    /// # Errors
    /// Returns an error when the answer is not `Have`.
    pub fn have(self, path: &Path) -> Result<Digest> {
        match self {
            Self::Have(d) => Ok(d),
            Self::Absent => Err(Error::new(format!("{} is absent", path.display()))),
            Self::Refused(r) => Err(Error::new(format!(
                "{} is refused: {}",
                path.display(),
                r.name()
            ))),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

/// Reads the file now. It never uses a cached digest.
#[must_use]
pub fn reread(path: &Path) -> Answer {
    match check_plain_file(path) {
        Some(answer) => answer,
        None => match hash_file(path) {
            Ok(d) => Answer::Have(d),
            Err(e) => Answer::of_error(&e, path),
        },
    }
}

fn check_plain_file(path: &Path) -> Option<Answer> {
    match fs::metadata(path) {
        Err(e) => Some(Answer::of_error(&e, path)),
        Ok(m) if !m.is_file() => Some(Answer::Refused(Refusal::NotAFile)),
        Ok(_) => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fingerprint {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

impl Fingerprint {
    /// # Errors
    /// Returns an error when the file cannot be inspected.
    pub fn of(path: &Path) -> io::Result<Self> {
        Self::from_metadata(path, &fs::metadata(path)?)
    }

    fn from_metadata(path: &Path, meta: &fs::Metadata) -> io::Result<Self> {
        let found = Stat::with(path, meta)?;
        Ok(Self {
            dev: found.dev,
            ino: found.ino,
            size: found.size,
            mtime_ns: found.modified_ns,
            ctime_ns: found.changed_ns,
        })
    }

    #[must_use]
    pub fn ctime_ns(&self) -> i128 {
        self.ctime_ns
    }

    fn newest_ns(&self) -> i128 {
        self.mtime_ns.max(self.ctime_ns)
    }

    /// Whether the file was older than `at` by the racy margin. A later write then changes
    /// the fingerprint, so an equal fingerprint means equal content.
    #[must_use]
    pub fn settled_before(&self, at: Nanos) -> bool {
        at.0 - self.newest_ns() >= RACY_MARGIN_NS
    }

    /// The fields as fixed-width bytes, for a key that holds the fingerprint.
    #[must_use]
    pub fn to_bytes(self) -> Vec<u8> {
        let numbers = [self.dev, self.ino, self.size].map(u64::to_le_bytes);
        let times = [self.mtime_ns, self.ctime_ns].map(i128::to_le_bytes);
        [numbers.as_flattened(), times.as_flattened()].concat()
    }

    /// Reads the text of [`Fingerprint::to_text`].
    #[must_use]
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        let mut parts = text.split(' ');
        let fp = Self {
            dev: parts.next()?.parse().ok()?,
            ino: parts.next()?.parse().ok()?,
            size: parts.next()?.parse().ok()?,
            mtime_ns: parts.next()?.parse().ok()?,
            ctime_ns: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(fp)
    }

    #[must_use]
    pub(crate) fn to_text(self) -> String {
        format!(
            "{} {} {} {} {}",
            self.dev, self.ino, self.size, self.mtime_ns, self.ctime_ns
        )
    }
}

/// Nanoseconds since the Unix epoch.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Nanos(pub i128);

impl Nanos {
    #[must_use]
    pub fn now() -> Self {
        Self(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX)),
        )
    }
}

/// Stat fingerprints taken before a run, compared with stats taken after it.
#[derive(Default)]
pub struct Snapshot {
    /// `None` for a file that could not be examined before the run.
    before: HashMap<PathBuf, Option<Fingerprint>>,
}

impl Snapshot {
    pub fn record(&mut self, path: &Path) {
        self.before
            .insert(path.to_path_buf(), Fingerprint::of(path).ok());
    }

    /// Publish gate. A file seen before the run must be unchanged.
    /// A file first seen after the run must have a `ctime` older than the run start.
    #[must_use]
    pub fn unchanged(&self, path: &Path, run_start: Nanos) -> bool {
        Fingerprint::of(path).is_ok_and(|after| self.unchanged_at(path, after, run_start))
    }

    /// [`Snapshot::unchanged`] with a fingerprint that the caller took after the run.
    #[must_use]
    pub fn unchanged_at(&self, path: &Path, after: Fingerprint, run_start: Nanos) -> bool {
        match self.before.get(path) {
            Some(before) => *before == Some(after),
            None => after.ctime_ns() < run_start.0,
        }
    }

    /// True when nothing but the `ctime` of the file moved, as when another name was linked to
    /// it. A write that puts the old `mtime` back looks the same, so the caller must also know
    /// the content from before the run.
    #[must_use]
    pub fn kept_its_data(&self, path: &Path, after: Fingerprint, run_start: Nanos) -> bool {
        match self.before.get(path) {
            Some(Some(before)) => {
                let ctime_ns = after.ctime_ns;
                Fingerprint {
                    ctime_ns,
                    ..*before
                } == after
            }
            Some(None) => false,
            None => after.mtime_ns < run_start.0,
        }
    }
}

/// The stat fingerprint of a file, taken before its content is read. A later equal
/// fingerprint shows that the content did not change, under the racy rule of `DigestCache`:
/// the file must be older than the stamp by a margin, because a write in the same timestamp
/// tick can leave every field equal.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stamp {
    fp: Fingerprint,
    at: Nanos,
}

impl Stamp {
    #[must_use]
    pub fn take(path: &Path) -> Option<Self> {
        Self::taken_at(path, Nanos::now())
    }

    /// A stamp with a given time. Tests use it to reach the trusted case without a wait.
    #[must_use]
    pub fn taken_at(path: &Path, at: Nanos) -> Option<Self> {
        Fingerprint::of(path).ok().map(|fp| Self { fp, at })
    }

    /// True only when the file still has the stamped fingerprint and was old enough when the
    /// stamp was taken. False sends the caller to a full read.
    #[must_use]
    pub fn unchanged(&self, path: &Path) -> bool {
        self.at.0 - self.fp.newest_ns() >= RACY_MARGIN_NS
            && Fingerprint::of(path).is_ok_and(|now| now == self.fp)
    }
}

/// The stamps of the declared inputs of one call, by path.
#[derive(Default)]
pub struct Stamps(HashMap<PathBuf, Stamp>);

impl Stamps {
    /// Takes the stamp of `path`. Call it before the content is read.
    pub fn take(&mut self, path: &Path) {
        if let Some(stamp) = Stamp::take(path) {
            self.0.insert(path.to_path_buf(), stamp);
        }
    }

    #[must_use]
    pub(crate) fn unchanged(&self, path: &Path) -> bool {
        self.0.get(path).is_some_and(|s| s.unchanged(path))
    }
}

/// Maps a path to a digest. An entry is trusted only when the full stat fingerprint matches
/// and the file was already older than the entry by a margin (the git "racy" rule).
pub struct DigestCache {
    dir: PathBuf,
    hash: fn(&Path) -> io::Result<Digest>,
}

const RACY_MARGIN_NS: i128 = 2_000_000_000;

/// From this size on, a wait for the digest of another process is cheaper than a second read.
const LARGE: u64 = 1 << 20;

impl DigestCache {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self::with_hash(dir, hash_file)
    }

    /// A cache whose entries hold `hash` of a file. Each hash function needs its own `dir`.
    #[must_use]
    pub(crate) fn with_hash(dir: PathBuf, hash: fn(&Path) -> io::Result<Digest>) -> Self {
        Self { dir, hash }
    }

    #[must_use]
    pub fn answer(&self, path: &Path) -> Answer {
        if let Some(answer) = check_plain_file(path) {
            return answer;
        }
        match self.digest(path) {
            Ok(d) => Answer::Have(d),
            Err(e) => Answer::of_error(&e, path),
        }
    }

    fn digest(&self, path: &Path) -> io::Result<Digest> {
        let before = Fingerprint::of(path)?;
        let entry = self
            .dir
            .join(Digest::of(path.as_os_str().as_encoded_bytes()).to_hex());
        if let Some(digest) = Self::lookup(&entry, before) {
            return Ok(digest);
        }
        let is_kept = before.settled_before(Nanos::now());
        let turn = (is_kept && before.size >= LARGE).then(|| self.wait_for_turn(&entry));
        if let Some(Ok(_)) = &turn
            && let Some(digest) = Self::lookup(&entry, before)
        {
            return Ok(digest);
        }
        let recorded = Nanos::now().0;
        let digest = (self.hash)(path)?;
        let stable = Fingerprint::of(path).is_ok_and(|after| after == before);
        if stable && recorded - before.newest_ns() >= RACY_MARGIN_NS {
            self.store(&entry, before, recorded, digest);
        }
        Ok(digest)
    }

    /// Waits while another process hashes the file of `entry`. The processes that start with a
    /// build all need the same programs and libraries of the toolchain. A caller that gets no
    /// lock hashes the file too.
    fn wait_for_turn(&self, entry: &Path) -> io::Result<fs::File> {
        fs::create_dir_all(&self.dir)?;
        let lock = fs::File::create(entry.with_extension("lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn lookup(entry: &Path, fp: Fingerprint) -> Option<Digest> {
        let text = fs::read_to_string(entry).ok()?;
        let mut lines = text.lines();
        let head = lines.next()?;
        let digest = Digest::from_hex(lines.next()?)?;
        let (stored, recorded) = head.rsplit_once(' ')?;
        let recorded: i128 = recorded.parse().ok()?;
        let trusted = stored == fp.to_text() && recorded - fp.newest_ns() >= RACY_MARGIN_NS;
        trusted.then_some(digest)
    }

    fn store(&self, entry: &Path, fp: Fingerprint, recorded: i128, digest: Digest) {
        let tmp = entry.with_extension(format!("t{}", std::process::id()));
        let body = format!("{} {recorded}\n{digest}\n", fp.to_text());
        let written = fs::create_dir_all(&self.dir)
            .and_then(|()| fs::write(&tmp, body))
            .and_then(|()| fs::rename(&tmp, entry));
        if written.is_err() {
            // Best effort: the cache entry is optional, and a leftover temp file is harmless.
            let _ = fs::remove_file(&tmp);
        }
    }
}

/// A digest with the fingerprint of its file, and the time when the file was read.
#[derive(Clone, Copy)]
struct Entry {
    fp: Fingerprint,
    recorded: i128,
    digest: Digest,
}

impl Entry {
    fn answers(&self, now: Fingerprint) -> bool {
        self.fp == now && self.recorded - now.newest_ns() >= RACY_MARGIN_NS
    }

    fn to_line(self, path: &str) -> String {
        let (fp, recorded, digest) = (self.fp.to_text(), self.recorded, self.digest);
        format!("{fp}\t{recorded}\t{digest}\t{path}\n")
    }

    /// `None` for a line that a crash cut, also when the next line follows the cut directly: the
    /// digest then has the wrong length, or the path holds a tab.
    fn from_line(line: &str) -> Option<(String, Self)> {
        let mut parts = line.splitn(4, '\t');
        let fp = Fingerprint::from_text(parts.next()?)?;
        let recorded = parts.next()?.parse().ok()?;
        let digest = Digest::from_hex(parts.next()?)?;
        let path = parts.next()?.to_owned();
        Some((
            path,
            Self {
                fp,
                recorded,
                digest,
            },
        ))
    }
}

/// What a batch file holds after a call saves its batch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keeps {
    /// The entries that the last call used. One caller asks for the same files each time.
    LastCall,
    /// The entries of all calls. The calls append at the same time, and each one asks for
    /// other files.
    EachCall { lines: usize },
}

/// The stat cache entries of one caller in one file, so that a caller that asks for many
/// files reads one entry file instead of one per path. An entry follows the trust rule of
/// [`DigestCache`]: an equal fingerprint, taken when the file was older than the racy margin.
/// A path with no trusted entry goes to the [`DigestCache`].
pub struct Batch<'a> {
    cache: &'a DigestCache,
    file: PathBuf,
    keeps: Keeps,
    old: HashMap<String, Entry>,
    new: Vec<(String, Entry)>,
}

/// A shared batch file is written again without its replaced entries when it has more lines than
/// this beyond two for each path.
const SPARE_LINES: usize = 1000;

impl DigestCache {
    /// The batch of the caller `name`. The first run of a caller has no batch file yet.
    ///
    /// # Errors
    /// Returns an error when the batch file exists and cannot be read.
    pub fn batch(&self, name: &str) -> Result<Batch<'_>> {
        self.open_batch(name, |_| Keeps::LastCall)
    }

    /// The batch `name` of many callers that run at the same time, such as the units of one
    /// target directory.
    ///
    /// # Errors
    /// Returns an error when the batch file exists and cannot be read.
    pub fn shared_batch(&self, name: &str) -> Result<Batch<'_>> {
        self.open_batch(name, |lines| Keeps::EachCall { lines })
    }

    fn open_batch(&self, name: &str, keeps: impl FnOnce(usize) -> Keeps) -> Result<Batch<'_>> {
        let file = self
            .dir
            .join("batch")
            .join(Digest::of(name.as_bytes()).to_hex());
        let bytes = present(fs::read(&file)).context(file.display())?;
        let text = bytes.unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        Ok(Batch {
            cache: self,
            file,
            keeps: keeps(text.lines().count()),
            old: text.lines().filter_map(Entry::from_line).collect(),
            new: Vec::new(),
        })
    }
}

impl Batch<'_> {
    /// The answer, and the fingerprint of the file taken before the answer.
    pub fn answer_with_fingerprint(&mut self, path: &Path) -> (Answer, Option<Fingerprint>) {
        let before = match fs::metadata(path) {
            Err(e) => return (Answer::of_error(&e, path), None),
            Ok(m) if !m.is_file() => return (Answer::Refused(Refusal::NotAFile), None),
            Ok(m) => match Fingerprint::from_metadata(path, &m) {
                Ok(before) => before,
                Err(e) => return (Answer::of_error(&e, path), None),
            },
        };
        let Some(text) = path.to_str().filter(|t| !t.contains(['\t', '\n', '\r'])) else {
            return (self.cache.answer(path), Some(before));
        };
        if let Some(entry) = self.old.get(text).filter(|entry| entry.answers(before)) {
            if self.keeps == Keeps::LastCall {
                self.new.push((text.to_owned(), *entry));
            }
            return (Answer::Have(entry.digest), Some(before));
        }
        let recorded = Nanos::now().0;
        let answer = self.cache.answer(path);
        if let Answer::Have(digest) = answer
            && Fingerprint::of(path).is_ok_and(|after| after == before)
            && recorded - before.newest_ns() >= RACY_MARGIN_NS
        {
            let entry = Entry {
                fp: before,
                recorded,
                digest,
            };
            self.new.push((text.to_owned(), entry));
            if self.keeps != Keeps::LastCall {
                self.old.insert(text.to_owned(), entry);
            }
        }
        (answer, Some(before))
    }

    pub fn answer(&mut self, path: &Path) -> Answer {
        let (answer, _) = self.answer_with_fingerprint(path);
        answer
    }

    /// The digests of the files that a shared batch knows.
    pub fn digests(&self) -> impl Iterator<Item = Digest> {
        self.old.values().map(|entry| entry.digest)
    }

    /// Writes the entries of this run. A failure keeps the old file, which stays correct. A call
    /// that appends while another one writes the shared file again can lose its entries, and the
    /// next call then asks the [`DigestCache`].
    pub fn save(self) {
        let new = || self.new.iter().map(|(path, entry)| entry.to_line(path));
        // Best effort: the entries are optional, and a leftover temp file is harmless.
        let _ = match self.keeps {
            Keeps::LastCall => write_atomic(&self.file, new().collect::<String>().as_bytes()),
            Keeps::EachCall { .. } if self.new.is_empty() => Ok(()),
            Keeps::EachCall { lines } if lines > 2 * self.old.len() + SPARE_LINES => {
                let all = self.old.iter().map(|(path, entry)| entry.to_line(path));
                write_atomic(&self.file, all.collect::<String>().as_bytes())
            }
            Keeps::EachCall { .. } => append(&self.file, new().collect::<String>().as_bytes()),
        };
    }
}
