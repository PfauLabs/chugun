use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

use chugun_store::ContentKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::digest::{ActionKind, Digest, EnvDigest, EnvHasher, EnvName, K1, K2, KeyHasher};
use crate::error::{Context, Error, Result};
use crate::files::present;
use crate::roots::{RootName, Roots, TokenPath};
use crate::snapshot::{Answer, DigestCache};

pub const FORMAT_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 1 << 20;

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpecId(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobKey(pub ContentKey);

impl Serialize for BlobKey {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BlobKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        ContentKey::from_str(&text)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for BlobKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Read {
    File {
        path: TokenPath,
        digest: Digest,
    },
    Absent {
        path: TokenPath,
    },
    Env {
        name: EnvName,
        digest: EnvDigest,
    },
    Roots {
        names: Vec<RootName>,
        digest: Digest,
    },
    /// No listed directory holds a file with the name of a listed file, except at the path
    /// of that file. The record stores one entry for all pairs.
    Unique {
        files: Vec<TokenPath>,
        dirs: Vec<TokenPath>,
    },
    /// A digest that the tool derives from an input the core does not interpret.
    Derived {
        spec: SpecId,
        digest: Digest,
    },
}

/// Name of an output role. The tool defines the names.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(transparent)]
pub struct Role(String);

impl Role {
    /// An output whose bytes differ between equal runs, such as the PDB file of MSVC. An audit
    /// does not compare it.
    pub const VARIES: &str = "varies";

    #[must_use]
    pub fn new(name: &str) -> Self {
        Self(name.to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What dependents read from an output. A dependent keys on the digest of its
/// interface inputs only, which keeps early cutoff possible.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Exposure {
    Interface,
    Implementation,
    Auxiliary,
}

/// How a hit delivers the blob.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Form {
    File,
    /// Text with root tokens. The tool may finish it with a hook.
    Template,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Output {
    pub role: Role,
    pub exposure: Exposure,
    pub form: Form,
    pub name: String,
    pub blob: BlobKey,
    pub size: u64,
    /// A hit sets the execute bits on the delivered file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
    /// A hit leaves an existing file as it is when it holds this blob already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Record {
    pub v: u32,
    pub k1: K1,
    pub k2: K2,
    pub tool: String,
    pub kind: ActionKind,
    pub label: String,
    pub reads: Vec<Read>,
    pub outputs: Vec<Output>,
    pub stdout_blob: Option<BlobKey>,
    pub stderr_blob: Option<BlobKey>,
    pub created_ns: u64,
    /// Records of one group replace each other: a newer record makes an older one superseded.
    /// The group is not part of any key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl Record {
    /// Every blob that a hit needs.
    pub fn blobs(&self) -> impl Iterator<Item = &BlobKey> {
        let outputs = self.outputs.iter().map(|o| &o.blob);
        outputs.chain(&self.stdout_blob).chain(&self.stderr_blob)
    }
}

impl Record {
    /// # Errors
    /// Returns an error when the reads cannot be encoded.
    pub fn k2(kind: &ActionKind, k1: &K1, reads: &[Read]) -> Result<K2> {
        let mut h = KeyHasher::for_action(kind);
        h.str("phase", "k2");
        h.digest("k1", &k1.0);
        h.bytes("reads", &serde_json::to_vec(reads)?);
        Ok(K2(h.finish()))
    }
}

/// Phase 2 of the key: one directory per `K1`, one JSON file per read-set variant.
pub struct ActionCache {
    dir: PathBuf,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub records: Vec<Record>,
    /// The modification time of each record file. A hit sets it to the time of the hit.
    pub stamps: BTreeMap<K2, SystemTime>,
    /// Files that this build cannot read as a record.
    pub opaque: Vec<Opaque>,
    /// Files whose bytes cannot be read.
    pub unreadable: usize,
}

/// A file in the record directory that is not a record of this format: an older shape, a
/// newer version, or a torn write. No lookup of this build serves it.
#[derive(Debug)]
pub struct Opaque {
    pub path: PathBuf,
    /// The key of the directory that holds the file, when the directory name is a key.
    pub k1: Option<K1>,
    /// Every content key that the text of the file names.
    pub blobs: BTreeSet<ContentKey>,
    pub modified: SystemTime,
}

impl ActionCache {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn k1_dir(&self, k1: &K1) -> PathBuf {
        let (shard, name) = k1.0.shard();
        self.dir.join(shard).join(name)
    }

    /// Records for `k1`, newest first. A torn or foreign-version file is skipped.
    #[must_use]
    pub fn candidates(&self, k1: &K1) -> Vec<Record> {
        let Ok(listing) = fs::read_dir(self.k1_dir(k1)) else {
            return Vec::new();
        };
        let mut records: Vec<Record> = listing
            .flatten()
            .filter(|e| e.path().extension() == Some(OsStr::new("json")))
            .filter_map(|e| fs::read(e.path()).ok())
            .filter_map(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
            .filter(|r| r.v == FORMAT_VERSION && r.k1 == *k1)
            .collect();
        records.sort_by_key(|r| std::cmp::Reverse(r.created_ns));
        records
    }

    /// Every record file with its stamp, the files that are not a record of this format, and
    /// the number of files and directories that cannot be read.
    #[must_use]
    pub fn scan(&self) -> Scan {
        self.scan_since(&Scan::default())
    }

    /// The same for the files that are new or have another stamp than in `before`.
    #[must_use]
    pub fn scan_since(&self, before: &Scan) -> Scan {
        let opaque: BTreeMap<&Path, SystemTime> = before
            .opaque
            .iter()
            .map(|o| (o.path.as_path(), o.modified))
            .collect();
        let known = |path: &Path, modified: SystemTime| {
            let name = path.file_stem().and_then(OsStr::to_str);
            let k2 = name.and_then(Digest::from_hex).map(K2);
            let stamp = k2.and_then(|k2| before.stamps.get(&k2));
            stamp.or_else(|| opaque.get(path)) == Some(&modified)
        };
        let mut scan = Scan::default();
        for path in self.files(&mut scan.unreadable) {
            // The file can go between two looks at it. It then holds nothing.
            let modified = present(fs::metadata(&path).and_then(|m| m.modified()));
            let modified = match modified {
                Ok(Some(modified)) if known(&path, modified) => continue,
                Ok(Some(modified)) => modified,
                Ok(None) => continue,
                Err(_) => {
                    scan.unreadable += 1;
                    continue;
                }
            };
            let bytes = match present(fs::read(&path)) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(_) => {
                    scan.unreadable += 1;
                    continue;
                }
            };
            let record = serde_json::from_slice::<Record>(&bytes)
                .ok()
                .filter(|r| r.v == FORMAT_VERSION && self.path(&r.k1, &r.k2) == path);
            match record {
                Some(record) => {
                    scan.stamps.insert(record.k2, modified);
                    scan.records.push(record);
                }
                None => scan.opaque.push(Opaque {
                    k1: key_of_dir(&path),
                    blobs: named_blobs(&bytes),
                    path,
                    modified,
                }),
            }
        }
        scan
    }

    /// The record files. `unreadable` gets the number of directories that cannot be listed.
    fn files(&self, unreadable: &mut usize) -> Vec<PathBuf> {
        let mut level = vec![self.dir.clone()];
        for _ in 0..3 {
            let mut next = Vec::new();
            for dir in level {
                let listed = present(fs::read_dir(&dir)).and_then(|entries| {
                    let entries = entries.into_iter().flatten();
                    entries
                        .map(|e| e.map(|e| e.path()))
                        .collect::<io::Result<Vec<_>>>()
                });
                match listed {
                    Ok(paths) => next.extend(paths),
                    // A plain file beside the directories holds no record.
                    Err(e) if e.kind() == io::ErrorKind::NotADirectory => {}
                    Err(_) => *unreadable += 1,
                }
            }
            level = next;
        }
        level.retain(|path| path.extension() == Some(OsStr::new("json")));
        level
    }

    /// Marks a record as used now. A failure leaves the old stamp, which only makes the record
    /// an earlier candidate for eviction.
    pub(crate) fn touch(&self, record: &Record) {
        let target = self.path(&record.k1, &record.k2);
        // Best effort: a failed call leaves the old time, so the record only looks less recent.
        let _ = chugun_store::os::touch(&target);
    }

    /// The file of a record.
    #[must_use]
    pub fn path(&self, k1: &K1, k2: &K2) -> PathBuf {
        self.k1_dir(k1).join(format!("{k2}.json"))
    }

    /// Removes one record. Its blobs stay until a sweep finds them unreferenced.
    ///
    /// # Errors
    /// Returns an error when the file exists and cannot be removed.
    pub fn remove(&self, k1: &K1, k2: &K2) -> Result<()> {
        let target = self.path(k1, k2);
        present(fs::remove_file(&target)).context(target.display())?;
        Ok(())
    }

    /// The first record for a given `K2` stays. A later one is dropped.
    ///
    /// # Errors
    /// Returns an error when the record cannot be written.
    pub fn publish(&self, record: &Record) -> Result<()> {
        let bytes = serde_json::to_vec(&serde_json::to_value(record)?)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(Error::new("record too large"));
        }
        let dir = self.k1_dir(&record.k1);
        fs::create_dir_all(&dir).context(dir.display())?;
        let target = dir.join(format!("{}.json", record.k2));
        let tmp = dir.join(format!("{}.tmp{}", record.k2, std::process::id()));
        fs::write(&tmp, bytes).context(tmp.display())?;
        let linked = fs::hard_link(&tmp, &target);
        // Best effort: a leftover temp file is harmless.
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e).context(target.display()),
        }
    }
}

fn key_of_dir(file: &Path) -> Option<K1> {
    let dir = file.parent()?;
    let shard = dir.parent()?.file_name()?.to_str()?;
    let rest = dir.file_name()?.to_str()?;
    Digest::from_hex(&format!("{shard}{rest}")).map(K1)
}

/// The content keys in `bytes`: each `<algorithm>:<64 hex digits>` that parses. A shape that
/// writes a key in another form holds nothing, and a sweep can delete its blob; a later
/// lookup of that shape then misses.
fn named_blobs(bytes: &[u8]) -> BTreeSet<ContentKey> {
    const HEX: usize = 64;
    let mut parts = bytes.split(|b| *b == b':');
    let mut before = parts.next();
    let mut found = BTreeSet::new();
    for part in parts {
        let algorithm = before.and_then(|b| b.rsplit(|b| !b.is_ascii_alphanumeric()).next());
        let digest = part.first_chunk::<HEX>();
        before = Some(part);
        if let (Some(algorithm), Some(digest)) = (algorithm, digest)
            && let Ok(text) = String::from_utf8([algorithm, b":", digest].concat())
            && let Ok(key) = ContentKey::from_str(&text)
        {
            found.insert(key);
        }
    }
    found
}

pub(crate) struct Verifier<'a> {
    pub roots: &'a Roots,
    pub cache: &'a DigestCache,
    pub env_hasher: &'a EnvHasher,
    /// Recomputes a derived digest for a spec. `None` means the spec does not apply.
    pub derived: &'a dyn Fn(&SpecId) -> Option<Digest>,
}

impl Verifier<'_> {
    /// Phase 2 check: every read of the record must hold in the current world.
    #[must_use]
    pub fn holds(&self, reads: &[Read]) -> bool {
        reads.iter().all(|r| self.one(r))
    }

    fn unique(&self, files: &[TokenPath], dirs: &[TokenPath]) -> bool {
        let resolve = |tokens: &[TokenPath]| -> Option<Vec<PathBuf>> {
            tokens.iter().map(|t| self.roots.resolve(t)).collect()
        };
        let (Some(files), Some(dirs)) = (resolve(files), resolve(dirs)) else {
            return false;
        };
        let mut listings = Vec::new();
        for dir in dirs {
            let names: HashSet<OsString> = match fs::read_dir(&dir) {
                Ok(listing) => {
                    let entries: io::Result<Vec<_>> = listing.collect();
                    let Ok(entries) = entries else {
                        return false;
                    };
                    entries.iter().map(DirEntry::file_name).collect()
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => HashSet::new(),
                Err(_) => return false,
            };
            listings.push((dir, names));
        }
        files.iter().all(|file| {
            let Some(name) = file.file_name() else {
                return false;
            };
            listings
                .iter()
                .all(|(dir, names)| !names.contains(name) || dir.join(name) == *file)
        })
    }

    fn one(&self, read: &Read) -> bool {
        match read {
            Read::File { path, digest } => self
                .roots
                .resolve(path)
                .is_some_and(|p| self.cache.answer(&p) == Answer::Have(*digest)),
            Read::Absent { path } => self
                .roots
                .resolve(path)
                .is_some_and(|p| self.cache.answer(&p) == Answer::Absent),
            Read::Unique { files, dirs } => self.unique(files, dirs),
            Read::Env { name, digest } => {
                let value = std::env::var_os(&name.0);
                let text = value.as_deref().map(|v| self.roots.env_text(v));
                self.env_hasher.digest(name, text.as_deref()) == *digest
            }
            Read::Roots { names, digest } => self.roots.digest_of(names) == *digest,
            Read::Derived { spec, digest } => (self.derived)(spec).is_some_and(|d| d == *digest),
        }
    }
}
